#!/usr/bin/env python3
"""Extract the Garmin Personal API OpenAPI document from its public Swagger UI."""
import argparse
from html.parser import HTMLParser
import json
from pathlib import Path
import re
from urllib.parse import urljoin, urlsplit
from urllib.request import urlopen


DOCS = "https://developer.garmin.com/gc-developer-program/personal/swagger-docs/"
VO2_PATH = "/metrics-service/metrics/maxmet/daily/{startDate}/{endDate}"
EMBEDDED = re.compile(r"""JSON\.parse\(\s*(['"])((?:\\.|(?!\1)[^\\])*)\1\s*\)""")
ESCAPE = re.compile(r"""\\(?:x[0-9a-fA-F]{2}|u[0-9a-fA-F]{4}|\r?\n|.)""")


class Scripts(HTMLParser):
    def __init__(self):
        super().__init__()
        self.urls = []

    def handle_starttag(self, tag, attrs):
        source = dict(attrs).get("src")
        if tag == "script" and source:
            url = urljoin(DOCS, source)
            if urlsplit(url).netloc == urlsplit(DOCS).netloc:
                self.urls.append(url)


def unescape(match):
    code = match[0][1:]
    if code.startswith(("u", "x")) and len(code) > 1:
        return chr(int(code[1:], 16))
    return {"n": "\n", "r": "\r", "t": "\t", "b": "\b", "f": "\f", "v": "\v",
            "\n": "", "\r\n": ""}.get(code, code)


def extract_spec(source):
    for match in EMBEDDED.finditer(source):
        literal = match[2]
        if "Garmin Connect Personal API" not in literal or "openapi" not in literal:
            continue
        spec = json.loads(ESCAPE.sub(unescape, literal))
        if spec.get("info", {}).get("title") != "Garmin Connect Personal API":
            continue
        if "get" not in spec.get("paths", {}).get(VO2_PATH, {}):
            raise ValueError(f"Garmin specification lacks GET {VO2_PATH}")
        return spec
    raise ValueError("Garmin Personal API OpenAPI document was not found")


def download(url):
    with urlopen(url, timeout=30) as response:
        return response.read().decode("utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bundle", type=Path, help="Extract from a previously downloaded bundle")
    parser.add_argument("--output", type=Path,
                        default=Path(__file__).resolve().parents[1] / "api/openapi.json")
    args = parser.parse_args()
    if args.bundle:
        spec = extract_spec(args.bundle.read_text(encoding="utf-8"))
    else:
        scripts = Scripts()
        scripts.feed(download(DOCS))
        for url in sorted(scripts.urls, key=lambda u: "personal-swagger-docs" not in u):
            source = download(url)
            if "Garmin Connect Personal API" in source and "openapi" in source:
                spec = extract_spec(source)
                break
        else:
            raise ValueError("Garmin Swagger UI bundle was not found")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    print(f"Verified GET {VO2_PATH}")


if __name__ == "__main__":
    main()
