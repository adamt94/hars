"""Generate HA 2026.6.1 slug fragments with python -I scripts/vectors/slug.py.

Keep the intermediate ASCII before entity decoding and numeric cleanup. Store distinct 256-character pages and deduplicate ASCII
fragments. Input is HA's util.slugify with text-unidecode 1.3 (Artistic
License, see THIRD-PARTY-LICENSES.txt). No Python dependency at runtime.
"""
from importlib.metadata import version
from pathlib import Path
from struct import pack
import re
import unicodedata
import text_unidecode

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
            fragment = text_unidecode.unidecode(unicodedata.normalize("NFKD", c)).encode("ascii")
        if fragment not in offsets:
            offsets[fragment] = len(pool)
            pool.extend(bytes([len(fragment)]) + fragment)
        page.extend(pack("<H", offsets[fragment]))
    index.append(pages.setdefault(bytes(page), len(pages)))
out = Path(__file__).resolve().parents[2] / "crates/ha-core/src/slug.bin"
out.write_bytes(bytes([len(pages)]) + index + b"".join(pages) + pool)
print(len(pages), len(pool), out.stat().st_size)

# python-slugify resolves HTML references *after* transliteration. Retain
# named references and non-ASCII numeric ones which produce ASCII letters
# or numbers. All other valid non-ASCII numeric references separate words.
from html.entities import name2codepoint

refs = {name: chr(code) for name, code in name2codepoint.items()}
for i in range(128, 0x110000):
    # Keep every comma until the runtime sees the adjacent characters.
    # U+1F102, for instance, decomposes to "1," and may precede a digit.
    norm = unicodedata.normalize("NFKD", chr(i)).lower().replace("'", "")
    fragment = re.sub("[^a-z0-9,]+", "_", norm)
    if fragment != "_":
        refs[f"#{i}"] = fragment
with out.with_name("slug_refs.bin").open("wb") as file:
    for key, value in sorted(refs.items()):
        assert len(key) <= 8 and len(value) <= 6
        file.write(pack("8s6s", key.encode("ascii"), value.encode("utf-8")))

import json
names = ["1，000", "1,000", "1﹐000", "A &#65; &#1114112; B",
         "A &#x41; &#x110000; B", "&#65;&#x110000;", "&amp;#65;",
         "&#38;#x41;", "&#38;#65;", "&#xFF11;，２", "1&#65292;2", "A &amp; B", "A&B", "Caf&eacute; Shop", "a&#x41;b",
         "a&#233;b", "&#x4f60;", "a&#39;b", "1,2,3", "1,,2", "a&bogus;b",
         "a&#x110000;b", "a&#44;b", "a&copy;b", "1&#44;2", "한글", "Щётка"]
# All ten DIGIT ... COMMA characters, with and without a following digit.
for code in range(0x1F101, 0x1F10B):
    names.extend([f"Garage &#{code};1", f"Garage &#x{code:X};A"])
names.extend(["Garage &#127234;&#50;", "Garage &#127234;,1", "Garage 1,&#65287;2"])
out.with_name("slug_cases.json").write_text(
    json.dumps({name: slugify(name) for name in names}, indent=2) + "\n")
