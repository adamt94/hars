"""Generate HA 2026.6.1 slug fragments with python -I scripts/vectors/slug.py.

Probe each character between ASCII letters to retain any leading or trailing
word boundary. Store distinct 256-character pages and deduplicate ASCII
fragments. Input is HA's util.slugify with text-unidecode 1.3 (Artistic
License, see THIRD-PARTY-LICENSES.txt). No Python dependency at runtime.
"""
from importlib.metadata import version
from pathlib import Path
from struct import pack
import unicodedata

from homeassistant.util import slugify

assert version("homeassistant") == "2026.6.1"
assert version("text-unidecode") == "1.3"
pool = bytearray()
offsets = {}
pages = {}
index = bytearray()
for base in range(0, 0x110000, 256):
    page = bytearray()
    for i in range(base, base + 256):
        c = chr(i)
        # Hangul syllables decompose into two or three Jamo at runtime.
        # text-unidecode has no entries above the BMP. Compatibility
        # decompositions (e.g. mathematical letters) can still contribute.
        if 0xAC00 <= i <= 0xD7A3 or 0xD800 <= i <= 0xDFFF or (i > 0xFFFF and unicodedata.normalize("NFKD", c) == c):
            fragment = b""
        else:
            fragment = slugify("x" + c + "x")[1:-1].encode("ascii")
        if fragment not in offsets:
            offsets[fragment] = len(pool)
            pool.extend(bytes([len(fragment)]) + fragment)
        page.extend(pack("<H", offsets[fragment]))
    index.append(pages.setdefault(bytes(page), len(pages)))
out = Path(__file__).resolve().parents[2] / "crates/ha-core/src/slug.bin"
out.write_bytes(bytes([len(pages)]) + index + b"".join(pages) + pool)
print(len(pages), len(pool), out.stat().st_size)
