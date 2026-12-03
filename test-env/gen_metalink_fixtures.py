#!/usr/bin/env python3
"""Deterministic Metalink fixtures for the stage-5 app-replay cases.

Every XML file is self-made (TEST-ENV section 1.2 "only copies") and points at
loopback fixture files served by test-env/httpserver.py on 127.0.0.1:18080.
Checksums are computed from the same fixed 256-byte pattern used by setup.sh,
so no real download, user file or public Metalink is involved.
"""

import hashlib
import shutil
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ML = ROOT / "test-env/fixtures/metalink"
HTTP = ROOT / "test-env/fixtures/http"
BASE = "http://127.0.0.1:18080"
LOCALHOST = "http://localhost:18080"
V4_NS = "urn:ietf:params:xml:ns:metalink"
V3_NS = "http://www.metalinker.org/"


def pattern(size):
    return (bytes(range(256)) * ((size // 256) + 1))[:size]


def digest(name, kind):
    sizes = {
        "1kib.bin": 1024,
        "1mib.bin": 1024 * 1024,
        "empty.bin": 0,
        "escaped.bin": 1024,
        "pwned.bin": 1024,
    }
    data = pattern(sizes[Path(name).name])
    algorithm = kind.replace("-", "")
    return getattr(hashlib, algorithm)(data).hexdigest()


def v4_file(name, size, hashes, urls, extra=""):
    digest_xml = "".join(
        f"    <hash type='{kind}'>{digest(name, kind)}</hash>\n" for kind in hashes
    )
    url_xml = "".join(f"    <url>{url}</url>\n" for url in urls)
    return (
        f"  <file name='{name}'>\n"
        f"    <size>{size}</size>\n"
        f"{digest_xml}{url_xml}{extra}  </file>\n"
    )


def v4(files):
    return (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n" + files + "</metalink>\n"
    )


def v3(name, size, kind, url):
    return (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink version='3.0' xmlns='{V3_NS}'>\n"
        "  <files>\n"
        f"    <file name='{name}'>\n"
        f"      <size>{size}</size>\n"
        "      <verification>\n"
        f"        <hash type='{kind}'>{digest(name, kind)}</hash>\n"
        "      </verification>\n"
        "      <resources>\n"
        f"        <url type='http'>{url}</url>\n"
        "      </resources>\n"
        "    </file>\n"
        "  </files>\n"
        "</metalink>\n"
    )


def main():
    if ML.exists():
        shutil.rmtree(ML)
    ML.mkdir(parents=True)
    HTTP.mkdir(parents=True, exist_ok=True)

    fixtures = {}
    fixtures["single-v4.meta4"] = v4(
        v4_file("1mib.bin", 1048576, ["sha-1"], [f"{BASE}/1mib.bin"])
    )
    fixtures["single-v3.metalink"] = v3("1kib.bin", 1024, "sha1", f"{BASE}/1kib.bin")
    fixtures["multi-source.meta4"] = v4(
        v4_file(
            "1kib.bin",
            1024,
            ["sha-1"],
            [f"{BASE}/1kib.bin", f"{LOCALHOST}/1kib.bin"],
        )
    )
    fixtures["two-files.meta4"] = v4(
        v4_file("1kib.bin", 1024, ["md5"], [f"{BASE}/1kib.bin"])
        + v4_file(
            "empty.bin",
            0,
            ["sha-256"],
            [f"{BASE}/empty.bin"],
        )
    )
    fixtures["relative.meta4"] = v4(
        v4_file("sub/1kib.bin", 1024, ["sha-1"], [f"{BASE}/1kib.bin"])
    )
    fixtures["bad-checksum.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='1kib.bin'>\n"
        "    <size>1024</size>\n"
        "    <hash type='sha-256'>0000000000000000000000000000000000000000000000000000000000000000</hash>\n"
        f"    <url>{BASE}/1kib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["malformed.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='truncated.bin'\n"
    )
    fixtures["metaurl.meta4"] = v4(
        v4_file(
            "single.bin",
            65536,
            [],
            [],
            extra="    <metaurl mediatype='torrent'>"
            f"{BASE}/web.torrent</metaurl>\n",
        )
    )

    # Review blockers: a traversal name must be rejected by the parser, and a
    # checksum failure in one entry must not cancel the other entries.
    fixtures["traversal-local.meta4"] = v4(
        v4_file("../escaped.bin", 1024, ["sha-1"], [f"{BASE}/1kib.bin"])
    )
    fixtures["traversal-remote.meta4"] = v4(
        v4_file("../../pwned.bin", 1024, ["sha-1"], [f"{BASE}/1kib.bin"])
    )
    fixtures["two-bad-first.meta4"] = v4(
        (
            "  <file name='1kib.bin'>\n"
            "    <size>1024</size>\n"
            "    <hash type='sha-256'>0000000000000000000000000000000000000000000000000000000000000000</hash>\n"
            f"    <url>{BASE}/1kib.bin</url>\n"
            "  </file>\n"
        )
        + v4_file("1mib.bin", 1048576, ["sha-1"], [f"{BASE}/1mib.bin"])
    )
    fixtures["two-good-first.meta4"] = v4(
        v4_file("1kib.bin", 1024, ["sha-1"], [f"{BASE}/1kib.bin"])
        + (
            "  <file name='1mib.bin'>\n"
            "    <size>1048576</size>\n"
            "    <hash type='sha-256'>0000000000000000000000000000000000000000000000000000000000000000</hash>\n"
            f"    <url>{BASE}/1mib.bin</url>\n"
            "  </file>\n"
        )
    )
    fixtures["two-second-exists.meta4"] = v4(
        v4_file("1kib.bin", 1024, ["sha-1"], [f"{BASE}/1kib.bin"])
        + v4_file("1mib.bin", 1048576, ["sha-1"], [f"{BASE}/1mib.bin"])
    )
    fixtures["truncated-eof.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='truncated.bin'>\n"
        "    <size>1048576</size>\n"
        f"    <url>{BASE}/trunc/1mib.bin/524288</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["multi-eof-fallback.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='multi.bin'>\n"
        "    <size>1048576</size>\n"
        f"    <url priority='1'>{BASE}/trunc/1mib.bin/524288</url>\n"
        f"    <url priority='2'>http://localhost:18080/1mib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["mixed-eof-checksum.meta4"] = v4(
        (
            "  <file name='truncated.bin'>\n"
            "    <size>1048576</size>\n"
            f"    <url>{BASE}/trunc/1mib.bin/524288</url>\n"
            "  </file>\n"
        )
        + (
            "  <file name='1kib.bin'>\n"
            "    <size>1024</size>\n"
            "    <hash type='sha-256'>0000000000000000000000000000000000000000000000000000000000000000</hash>\n"
            f"    <url>{BASE}/1kib.bin</url>\n"
            "  </file>\n"
        )
    )
    fixtures["same-host-no-fallback.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='multi.bin'>\n"
        "    <size>1048576</size>\n"
        f"    <url priority='1'>{BASE}/trunc/1mib.bin/524288</url>\n"
        f"    <url priority='2'>{BASE}/1mib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["all-truncated.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='multi.bin'>\n"
        "    <size>1048576</size>\n"
        f"    <url priority='1'>{BASE}/trunc/1mib.bin/524288</url>\n"
        f"    <url priority='2'>http://localhost:18080/trunc/1mib.bin/262144</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["all-404.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='gone.bin'><size>1024</size>\n"
        f"    <url>{BASE}/missing.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["no-size-truncated.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='nosize.bin'>\n"
        f"    <url priority='1'>{BASE}/trunc/1mib.bin/524288</url>\n"
        "    <url priority='2'>http://localhost:18080/1mib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["404-then-switch.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='multi.bin'><size>1048576</size>\n"
        f"    <url priority='1'>{BASE}/missing.bin</url>\n"
        f"    <url priority='2'>{BASE}/1mib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["status-401.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='denied.bin'><size>1024</size>\n"
        f"    <url>{BASE}/status/401</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )

    # CUID shapes from the 19:04Z review: CL != <size> retry on one URI, a
    # second 404 resource, and two entries failing under -j1. CUID numbers
    # themselves are normalized per EQUIVALENCE N13.
    fixtures["cuid-range-retry.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='range.bin'>\n"
        "    <size>1048576</size>\n"
        f"    <url>{BASE}/1kib.bin</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["cuid-second-resource-404.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='second.bin'>\n"
        "    <size>1024</size>\n"
        f"    <url priority='1'>{BASE}/status/404</url>\n"
        f"    <url priority='2'>{LOCALHOST}/status/404</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["cuid-two-entries-404.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='first.bin'><size>1024</size>\n"
        f"    <url>{BASE}/status/404</url>\n"
        "  </file>\n"
        "  <file name='second.bin'><size>1024</size>\n"
        f"    <url>{LOCALHOST}/status/404</url>\n"
        "  </file>\n"
        "</metalink>\n"
    )

    # Review 2026-12-02 19:05Z: misplaced elements must be silently ignored,
    # as aria2's SAX state machine pushes a skip state for unknown children.
    fixtures["misplaced-v4-resources-url.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='r1.bin'>\n"
        "    <size>1024</size>\n"
        f"    <resources><url>{BASE}/1kib.bin</url></resources>\n"
        "  </file>\n"
        "</metalink>\n"
    )
    fixtures["misplaced-v3-direct-url.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink version='3.0' xmlns='{V3_NS}'>\n"
        "  <files>\n"
        "    <file name='r2.bin'>\n"
        "      <size>1024</size>\n"
        f"      <url type='http'>{BASE}/1kib.bin</url>\n"
        "    </file>\n"
        "  </files>\n"
        "</metalink>\n"
    )
    fixtures["misplaced-v4-verification-hash.meta4"] = (
        "<?xml version='1.0' encoding='UTF-8'?>\n"
        f"<metalink xmlns='{V4_NS}'>\n"
        "  <file name='r3.bin'>\n"
        "    <size>1024</size>\n"
        f"    <url>{BASE}/1kib.bin</url>\n"
        "    <verification><hash type='sha-1'>0000000000000000000000000000000000000000</hash></verification>\n"
        "  </file>\n"
        "</metalink>\n"
    )

    for name, xml in fixtures.items():
        (ML / name).write_text(xml, encoding="utf-8")
        # The HTTP copy backs the --follow-metalink=mem remote case; the
        # reference case uses the local path under fixtures/metalink/.
        (HTTP / name).write_text(xml, encoding="utf-8")


if __name__ == "__main__":
    main()
