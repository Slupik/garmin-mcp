"""Generate and run a near-limit FIT workload to measure the Linux service's peak RSS."""
import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import resource
import struct
import tempfile
import threading
import time
import zipfile

from offline import http_rpc, http_service, mock
from synthetic_fit import START, crc, definition


FIT_SIZE = 24 * 1024**2 - 1024
ZIP_SIZE = 8 * 1024**2 - 1024
CEILING = 128 * 1024**2


def make_fixture(path):
    samples = 900_000
    sets = 20_000
    records = definition(0, 20, [(253, 4, 0x86), (3, 1, 0x02)])
    strides = struct.Struct("<BIB")
    data = bytearray(records)
    data.extend(bytes(samples * strides.size))
    for index in range(samples):
        strides.pack_into(data, len(records) + index * strides.size, 0, START + index, 90 + index % 67)
    data.extend(definition(1, 225, [(0, 4, 0x86), (3, 2, 0x84), (4, 2, 0x84),
                                    (5, 1, 0), (6, 4, 0x86), (7, 2, 0x84), (8, 2, 0x84)]))
    for index in range(sets):
        data.extend(struct.pack("<BIHHBIHH", 1, 30000, 8, 960, 1, START + index * 30, 28, 6))
    # A manufacturer-specific message models valid data irrelevant to strength sets.
    data.extend(definition(2, 0xFF00, [(0, 250, 7)]))
    data.extend((b"\x02" + bytes(250)) * ((FIT_SIZE - len(data) - 16) // 251))
    header = struct.pack("<BBHI4s", 14, 0x20, 2150, len(data), b".FIT")
    profile_size = len(data) + 16
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED, compresslevel=1) as output:
        with output.open("activity.fit", "w") as fit:
            fit.write(header)
            fit.write(struct.pack("<H", crc(header)))
            fit.write(data)
            fit.write(struct.pack("<H", crc(data)))
        padding = ZIP_SIZE - path.stat().st_size - 256
        if padding > 0:
            output.writestr("padding.bin", bytes(padding), compress_type=zipfile.ZIP_STORED)
    assert profile_size <= FIT_SIZE and FIT_SIZE - profile_size < 251
    assert 0 <= ZIP_SIZE - path.stat().st_size < 512
    print(f"Fixture: {profile_size:,} FIT bytes, {path.stat().st_size:,} ZIP bytes")


def run(path, ceiling):
    if not Path("/proc/self/status").is_file():
        raise RuntimeError("Run the RSS measurement on Linux")
    payload = path.read_bytes()
    in_flight = 0
    peak_downloads = 0
    mutex = threading.Lock()

    def download(_):
        nonlocal in_flight, peak_downloads
        with mutex:
            in_flight += 1
            peak_downloads = max(peak_downloads, in_flight)
        time.sleep(0.15)
        with mutex:
            in_flight -= 1
        return 200, payload

    ids = ("4001", "4002", "4003")
    paths = {f"/download-service/files/activity/{identifier}": download for identifier in ids}
    with tempfile.TemporaryDirectory() as cache, mock(responses=paths) as (url, requests):
        with http_service(url, GARMIN_CACHE_DIR=cache) as port, ThreadPoolExecutor(max_workers=3) as pool:
            def strength(identifier):
                params = {"name":"garmin_strength_sets","arguments":{"activityId":identifier,"pageSize":1}}
                status, _, envelope = http_rpc(port, "tools/call", params)
                assert status == 200 and envelope["result"]["structuredContent"]["status"] == "ok", envelope
                return envelope["result"]["structuredContent"]["data"]["totals"]["workSets"]
            exits = list(pool.map(strength, ids))
        assert exits == [20_000] * len(ids), exits
        assert peak_downloads == 1 and all(requests[path] == 1 for path in paths), requests
    rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss * 1024
    print(f"garmin-mcp peak RSS: {rss:,} bytes ({rss / 1024**2:.2f} MiB)")
    cgroup = Path("/sys/fs/cgroup/memory.peak")
    if cgroup.is_file():
        print(f"Container memory peak: {int(cgroup.read_text()):,} bytes")
        events = dict(line.split() for line in Path("/sys/fs/cgroup/memory.events").read_text().splitlines())
        if int(events.get("oom_kill", 0)):
            raise RuntimeError("Container recorded an OOM kill during the run")
    if rss >= ceiling:
        raise RuntimeError(f"Peak RSS exceeded the {ceiling:,}-byte ceiling")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    action = parser.add_mutually_exclusive_group(required=True)
    action.add_argument("--make", type=Path)
    action.add_argument("--run", type=Path)
    parser.add_argument("--ceiling", type=int, default=CEILING)
    args = parser.parse_args()
    if args.make:
        make_fixture(args.make)
    else:
        run(args.run, args.ceiling)


if __name__ == "__main__":
    main()
