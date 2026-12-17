"""Generate deterministic text and SVG inputs for the raster_load_bench example."""

import base64
import struct
import sys
import zlib
from pathlib import Path


def embedded_png() -> str:
    """A 128 × 128 RGBA8 image with an explicit sRGB declaration."""
    def chunk(kind: bytes, body: bytes) -> bytes:
        return struct.pack(">I", len(body)) + kind + body + struct.pack(">I", zlib.crc32(kind + body))

    header = struct.pack(">2I5B", 128, 128, 8, 6, 0, 0, 0)
    row = b"\0" + bytes((17, 31, 99, 255)) * 128
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"sRGB", b"\0")
    png += chunk(b"IDAT", zlib.compress(row * 128)) + chunk(b"IEND", b"")
    return base64.b64encode(png).decode("ascii")


def generate(root: Path) -> None:
    root.mkdir(parents=True, exist_ok=True)

    def write_fixture(name: str, data: bytes) -> None:
        path = root / name
        try:
            with path.open("xb") as stream:
                stream.write(data)
        except FileExistsError:
            if not path.is_file() or path.stat().st_size != len(data) or path.read_bytes() != data:
                raise

    def write_repeated(name: str, block: bytes, mib: int, bom: bytes = b"") -> None:
        copies = (mib * 1024 * 1024 - len(bom)) // len(block)
        write_fixture(name, bom + block * copies)

    log = "".join(
        f"2026-12-11T12:{i % 60:02}:10Z info file={i:06}.dng "
        f"stage=decode elapsed={i % 50}ms count={i % 17}\n"
        for i in range(1000)
    )
    mixed = "".join(
        f"{i:03}\tПроверка & <test>\t墨水 e\u0301   東京\t🌲 and some more text"
        + "x" * (i % 131)
        + ("\r\n", "\n", "\r")[i % 3]
        for i in range(1000)
    )
    indented = "".join(
        f"\tlet value = {i:06};\t// some moderately long lines indented with tabs (line {i}).\n"
        for i in range(1000)
    )
    write_fixture("small.txt", b"The quick brown fox jumps over the lazy dog.\n" * 8)
    write_fixture("page.txt", "\n".join(log.splitlines()[:64]).encode())
    write_repeated("spaces.txt", indented.encode(), 16)
    write_repeated("log.txt", log.encode(), 24)
    write_repeated("log_crlf.txt", log.replace("\n", "\r\n").encode(), 24)
    write_repeated("README", log.encode(), 24)
    write_repeated("long.txt", b"0123456789abcdef", 32)
    write_repeated("mixed.txt", mixed.encode(), 16)
    write_repeated("mixed_le.txt", mixed.encode("utf-16-le"), 24, b"\xff\xfe")
    write_repeated("mixed_be.txt", mixed.encode("utf-16-be"), 24, b"\xfe\xff")
    write_repeated("tabs.txt", b"\t\t\t\tx\n", 10)
    write_repeated("empty_lines.txt", b"\n", 16)

    def svg(name: str, content: str, width: int = 1064, height: int = 1184) -> None:
        document = f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}">{content}</svg>'
        write_fixture(name, document.encode())

    svg("solid.svg", '<rect width="1064" height="1184" fill="#fdfdfd"/>')
    svg("clear.svg", '<circle cx="50" cy="50" r="50" fill="red"/>')
    svg("translucent.svg", '<rect width="1064" height="1184" fill="#fdfdfd" fill-opacity="0.5"/>')
    squares = "".join(
        f'<rect x="{i % 100 * 10}" y="{i // 100 * 10}" width="10" height="10" '
        f'fill="#{i:06x}" opacity="{0.5 if i % 2 else 1.0}"/>'
        for i in range(10000)
    )
    svg("checker.svg", squares)
    items = "".join(f'<item data-id="{i}">metadata {i}</item>' for i in range(40000))
    svg("metadata.svg", f'<metadata>{items}</metadata><rect width="1024" height="768" fill="green"/>')
    svg("embed.svg", f'<image href="data:image/png;base64,{embedded_png()}" width="128" height="128"/>', 128, 128)


if __name__ == "__main__":
    generate(Path(sys.argv[1]) if len(sys.argv) > 1 else Path("target/bench/text-view/fixtures"))
