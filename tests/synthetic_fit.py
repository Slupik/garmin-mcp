"""Generate private-data-free FIT activity fixtures from binary definitions."""
import io
import struct
import zipfile


START = 1_164_729_600  # FIT epoch seconds
EPOCH = 631_065_600


def _crc_table():
    table = []
    for value in range(256):
        for _ in range(8):
            value = (value >> 1) ^ (0xA001 if value & 1 else 0)
        table.append(value)
    return table


CRC_TABLE = _crc_table()


def crc(data):
    value = 0
    for byte in data:
        value = (value >> 8) ^ CRC_TABLE[(value ^ byte) & 0xFF]
    return value


def definition(local, global_type, fields):
    return struct.pack("<BBBHB", 0x40 | local, 0, 0, global_type, len(fields)) + b"".join(bytes(field) for field in fields)


def envelope(data):
    header = struct.pack("<BBHI4s", 14, 0x20, 2150, len(data), b".FIT")
    return header + struct.pack("<H", crc(header)) + data + struct.pack("<H", crc(data))


def strength_activity():
    data = definition(0, 20, [(253, 4, 0x86), (3, 1, 0x02)])
    for offset, hr in [(0, 100), (1, 102), (2, 255), (3, 150), (4, 110), (5, 120)]:
        data += struct.pack("<BIB", 0, START + offset, hr)
    data += definition(1, 225, [(0, 4, 0x86), (3, 2, 0x84), (4, 2, 0x84), (5, 1, 0),
                                (6, 4, 0x86), (7, 4, 0x84), (8, 4, 0x84)])
    for duration_ms, reps, weight, kind, start, category, subtype in [
        (3000, 8, 961, 1, 0, (28, 8), (6, 1)),
        (2500, 65535, 65535, 0, 3, (65534, 28), (6, 6)),
        (1000, 5, 0, 1, 6, (8, 28), (65535, 6)),
    ]:
        data += struct.pack("<BIHHBIHHHH", 1, duration_ms, reps, weight, kind,
                            START + start, *category, *subtype)
    return envelope(data)


def archive(fit, *, store=False, extras=()):
    output = io.BytesIO()
    with zipfile.ZipFile(output, "w", zipfile.ZIP_STORED if store else zipfile.ZIP_DEFLATED) as zipped:
        zipped.writestr("123456_ACTIVITY.FIT", fit)
        for name, content in extras:
            zipped.writestr(name, content)
    return output.getvalue()
