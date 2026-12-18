#!/usr/bin/env python3
"""
Extracts fonts from read-only source archives into music-player-gpui/assets/fonts/,
parses real OpenType tables (`name`, `OS/2`, `fvar`) so GPUI-CE (Parley/Fontique)
matches every family, static variant, and variable weight axis accurately, and
generates src/generated_fonts.rs.
"""

import json
import re
import shutil
import struct
import zipfile
from pathlib import Path

GPUI_ROOT = Path(__file__).resolve().parent.parent
LOCAL_FONTS_SRC = GPUI_ROOT / "assets" / "fonts-src"
LEGACY_FONTS_READONLY_SRC = Path("/home/neutravo/Escritorio/scripts/music-player/fonts")
OUT_FONTS_DIR = GPUI_ROOT / "assets" / "fonts"
OUT_RS = GPUI_ROOT / "src" / "generated_fonts.rs"

FONT_EXTS = {".ttf", ".otf"}

FAMILY_LABELS = {
    "aldrich": "Aldrich",
    "alegreyasans": "Alegreya Sans",
    "alexandria": "Alexandria",
    "alumnisans": "Alumni Sans",
    "alumnisanspinstripe": "Alumni Sans Pinstripe",
    "alumnisanssc": "Alumni Sans SC",
    "aneklatin": "Anek Latin",
    "antonsc": "Anton SC",
    "anybody": "Anybody",
    "capitol-city": "Capitol City",
    "cutivemono": "Cutive Mono",
    "dia-clone": "Dia Clone",
    "expletussans": "Expletus Sans",
    "grimoire-noire": "Grimoire Noire",
    "heroes-assemble": "Heroes Assemble",
    "lekton": "Lekton",
    "majormonodisplay": "Major Mono Display",
    "techno-race-italic": "Techno Race Italic",
    "vt323": "VT323",
}

STANDARD_WEIGHTS = [
    (100, "Thin"),
    (200, "ExtraLight"),
    (300, "Light"),
    (400, "Regular"),
    (500, "Medium"),
    (600, "SemiBold"),
    (700, "Bold"),
    (800, "ExtraBold"),
    (900, "Black"),
]

KNOWN_STYLE_WORDS = {
    "regular", "italic", "bold", "thin", "light", "medium", "black",
    "semibold", "extrabold", "extralight", "condensed", "expanded",
    "outline", "gradient", "halftone", "laser", "straight", "wide",
    "bolditalic", "blackitalic", "lightitalic", "thinitalic",
    "mediumitalic", "extrabolditalic", "semibolditalic", "extralightitalic",
}


def slugify(text: str) -> str:
    s = re.sub(r"[^a-zA-Z0-9]+", "-", text.strip().lower()).strip("-")
    return s or "font"


def pretty_family_label(family_id: str) -> str:
    if family_id in FAMILY_LABELS:
        return FAMILY_LABELS[family_id]
    parts = [p for p in re.split(r"[-_]+", family_id) if p]
    return " ".join(p.upper() if len(p) <= 2 else p.capitalize() for p in parts)


def split_camel(s: str) -> str:
    s = re.sub(r"([a-z])([A-Z0-9])", r"\1 \2", s)
    s = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1 \2", s)
    s = re.sub(r"\b3\s*D\b", "3D", s)
    return re.sub(r"\s+", " ", s).strip()


def clean_variant_label(stem: str, family_label: str) -> str:
    cleaned = stem
    m = re.search(r"-([A-Za-z0-9]{4,6})$", cleaned)
    if m and m.group(1).lower() not in KNOWN_STYLE_WORDS:
        cleaned = cleaned[: m.start()]
    fam_compact = re.sub(r"[^a-zA-Z0-9]", "", family_label).lower()
    raw_compact = re.sub(r"[^a-zA-Z0-9]", "", cleaned).lower()
    if raw_compact == fam_compact:
        return "Regular"

    idx = 0
    matched = 0
    while idx < len(cleaned) and matched < len(fam_compact):
        ch = cleaned[idx]
        if ch.isalnum():
            if ch.lower() == fam_compact[matched]:
                matched += 1
            else:
                break
        idx += 1

    rest = cleaned[idx:] if matched == len(fam_compact) else cleaned
    rest = rest.lstrip("-_ ")
    if not rest:
        return "Regular"

    rest = rest.replace("Expandtalic", "ExpandedItalic")
    rest = re.sub(r"Straigh(?!t)", "Straight", rest)
    rest = rest.replace("Academyregular", "AcademyRegular")
    rest = rest.replace("wideItalic", "WideItalic")

    label = split_camel(rest.replace("-", " ").replace("_", " "))
    if label != "Regular" and label.endswith(" Regular"):
        label = label[: -len(" Regular")]
    return label or "Regular"


def variant_sort_key(label: str):
    low = label.lower()
    order = [
        "regular", "italic",
        "thin", "thin italic",
        "extralight", "extralight italic",
        "light", "light italic",
        "medium", "medium italic",
        "semibold", "semibold italic",
        "bold", "bold italic",
        "extrabold", "extrabold italic",
        "black", "black italic",
    ]
    if low in order:
        return (0, order.index(low), low)
    return (1, 0, low)


def parse_sfnt_tables(data: bytes) -> dict:
    """Returns mapping of 4-byte table tag -> (offset, length)."""
    tables = {}
    if len(data) < 12:
        return tables
    num_tables = struct.unpack(">H", data[4:6])[0]
    for i in range(num_tables):
        off = 12 + i * 16
        if off + 16 > len(data):
            break
        tag = data[off : off + 4]
        t_off, t_len = struct.unpack(">II", data[off + 8 : off + 16])
        if t_off + t_len <= len(data):
            tables[tag] = (t_off, t_len)
    return tables


def parse_name_table(data: bytes, tables: dict) -> dict:
    """Extracts OpenType name records by nameID, preferring Windows Unicode BMP / Mac Roman."""
    out = {}
    if b"name" not in tables:
        return out
    t_off, _ = tables[b"name"]
    if t_off + 6 > len(data):
        return out
    _, count, str_offset = struct.unpack(">HHH", data[t_off : t_off + 6])
    storage_base = t_off + str_offset
    best_prio = {}
    for i in range(count):
        rec_off = t_off + 6 + i * 12
        if rec_off + 12 > len(data):
            break
        platform_id, encoding_id, lang_id, name_id, length, offset = struct.unpack(
            ">HHHHHH", data[rec_off : rec_off + 12]
        )
        s_start = storage_base + offset
        s_end = s_start + length
        if s_end > len(data):
            continue
        raw = data[s_start:s_end]
        text = None
        prio = 0
        if platform_id == 3 and encoding_id in (1, 10):
            try:
                text = raw.decode("utf-16-be").strip()
                prio = 30 if lang_id == 0x0409 else 20
            except Exception:
                pass
        elif platform_id == 0:
            try:
                text = raw.decode("utf-16-be").strip()
                prio = 25
            except Exception:
                pass
        elif platform_id == 1 and encoding_id == 0:
            try:
                text = raw.decode("mac_roman").strip()
                prio = 15 if lang_id == 0 else 10
            except Exception:
                pass
        if text and prio > best_prio.get(name_id, -1):
            best_prio[name_id] = prio
            out[name_id] = text
    return out


def parse_os2(data: bytes, tables: dict):
    """Returns (weight_class, is_italic)."""
    if b"OS/2" not in tables:
        return (400, False)
    t_off, t_len = tables[b"OS/2"]
    if t_len < 64 or t_off + 64 > len(data):
        return (400, False)
    weight = struct.unpack(">H", data[t_off + 4 : t_off + 6])[0]
    fs_selection = struct.unpack(">H", data[t_off + 62 : t_off + 64])[0]
    is_italic = bool(fs_selection & 0x0001) or bool(fs_selection & 0x0200)
    weight = max(100, min(900, weight))
    return (weight, is_italic)


def parse_fvar_wght_range(data: bytes, tables: dict):
    if b"fvar" not in tables:
        return None
    fvar_off, _ = tables[b"fvar"]
    if fvar_off + 16 > len(data):
        return None
    axes_offset = struct.unpack(">H", data[fvar_off + 4 : fvar_off + 6])[0]
    axis_count = struct.unpack(">H", data[fvar_off + 8 : fvar_off + 10])[0]
    axis_size = struct.unpack(">H", data[fvar_off + 10 : fvar_off + 12])[0]
    pos = fvar_off + axes_offset
    for i in range(axis_count):
        a_off = pos + i * axis_size
        if a_off + 20 > len(data):
            break
        if data[a_off : a_off + 4] == b"wght":
            min_val = struct.unpack(">i", data[a_off + 4 : a_off + 8])[0] / 65536.0
            max_val = struct.unpack(">i", data[a_off + 12 : a_off + 16])[0] / 65536.0
            return (int(round(min_val)), int(round(max_val)))
    return None


def rust_str(s: str) -> str:
    return json.dumps(s, ensure_ascii=False)


def main():
    src_dirs = []
    if LOCAL_FONTS_SRC.exists():
        src_dirs.append(LOCAL_FONTS_SRC)
    if LEGACY_FONTS_READONLY_SRC.exists():
        src_dirs.append(LEGACY_FONTS_READONLY_SRC)

    if not src_dirs:
        print("No font source directory found.")
        return

    OUT_FONTS_DIR.mkdir(parents=True, exist_ok=True)
    for item in OUT_FONTS_DIR.iterdir():
        if item.is_dir():
            shutil.rmtree(item)
        else:
            item.unlink()

    families_raw = {}
    for src_dir in src_dirs:
        for entry in sorted(src_dir.iterdir()):
            name = entry.name
            if name.startswith(".") or "(1)" in name:
                continue
            if entry.is_file() and entry.suffix.lower() == ".zip":
                base = re.sub(r"-font$", "", entry.stem, flags=re.IGNORECASE)
                family_id = slugify(base)
                if family_id in families_raw:
                    continue
                with zipfile.ZipFile(entry) as zf:
                    for member in sorted(zf.namelist()):
                        if member.startswith("__MACOSX") or member.endswith("/"):
                            continue
                        ext = Path(member).suffix.lower()
                        if ext in FONT_EXTS:
                            families_raw.setdefault(family_id, []).append(
                                (Path(member).name, zf.read(member))
                            )
            elif entry.is_file() and entry.suffix.lower() in FONT_EXTS:
                prefix = entry.stem.split("-")[0]
                family_id = slugify(prefix)
                families_raw.setdefault(family_id, []).append((entry.name, entry.read_bytes()))

    asset_rel_paths = []
    rust_families = []

    for family_id in sorted(families_raw.keys()):
        files = families_raw[family_id]
        if not files:
            continue

        family_label = pretty_family_label(family_id)
        fam_out_dir = OUT_FONTS_DIR / family_id
        fam_out_dir.mkdir(parents=True, exist_ok=True)

        parsed = []
        for fname, data in files:
            ext = Path(fname).suffix.lower()
            out_name = slugify(Path(fname).stem) + ext
            out_path = fam_out_dir / out_name
            out_path.write_bytes(data)
            rel_path = f"assets/fonts/{family_id}/{out_name}"
            asset_rel_paths.append(rel_path)

            tables = parse_sfnt_tables(data)
            names = parse_name_table(data, tables)
            # Fontique prefers Typographic Family (16), then Family (1)
            ot_family = names.get(16) or names.get(1) or family_label
            weight_cls, os2_italic = parse_os2(data, tables)
            wght_range = parse_fvar_wght_range(data, tables)
            is_italic = os2_italic or ("italic" in Path(fname).stem.lower())
            parsed.append((fname, ot_family, weight_cls, wght_range, is_italic))

        has_variable = any(w is not None for (_, _, _, w, _) in parsed)
        variants = []

        if has_variable:
            for fname, ot_family, weight_cls, wght_range, is_italic in parsed:
                if wght_range:
                    min_w, max_w = wght_range
                    for w_val, w_label in STANDARD_WEIGHTS:
                        if min_w <= w_val <= max_w:
                            v_label = f"{w_label} Italic" if is_italic else w_label
                            if is_italic and w_label == "Regular":
                                v_label = "Italic"
                            variants.append({
                                "id": slugify(v_label),
                                "label": v_label,
                                "gpui_family": ot_family,
                                "weight": w_val,
                                "italic": is_italic,
                            })
                else:
                    v_label = clean_variant_label(Path(fname).stem, family_label)
                    variants.append({
                        "id": slugify(v_label),
                        "label": v_label,
                        "gpui_family": ot_family,
                        "weight": weight_cls,
                        "italic": is_italic,
                    })
        else:
            seen_vids = set()
            for fname, ot_family, weight_cls, _, is_italic in parsed:
                v_label = clean_variant_label(Path(fname).stem, family_label)
                v_id = slugify(v_label)
                if v_id in seen_vids:
                    v_id = slugify(Path(fname).stem)
                seen_vids.add(v_id)
                variants.append({
                    "id": v_id,
                    "label": v_label,
                    "gpui_family": ot_family,
                    "weight": weight_cls,
                    "italic": is_italic,
                })

        unique_variants = []
        seen_ids = set()
        for v in sorted(variants, key=lambda x: variant_sort_key(x["label"])):
            if v["id"] not in seen_ids:
                seen_ids.add(v["id"])
                unique_variants.append(v)

        default_variant_id = (
            "regular"
            if any(v["id"] == "regular" for v in unique_variants)
            else unique_variants[0]["id"]
        )

        rust_families.append({
            "id": family_id,
            "label": family_label,
            "default_variant_id": default_variant_id,
            "variants": unique_variants,
        })

    # Put Dia Clone first, then alphabetical (mirrors original app)
    rust_families.sort(key=lambda f: (0 if f["id"] == "dia-clone" else 1, f["label"].lower()))

    lines = [
        "// AUTO-GENERATED by scripts/prepare-fonts.py — do not edit manually",
        "",
        "#[derive(Debug, Clone, Copy, PartialEq, Eq)]",
        "pub struct FontVariantSpec {",
        "    pub id: &'static str,",
        "    pub label: &'static str,",
        "    pub gpui_family: &'static str,",
        "    pub weight: u16,",
        "    pub italic: bool,",
        "}",
        "",
        "#[derive(Debug, Clone, Copy)]",
        "pub struct FontFamilySpec {",
        "    pub id: &'static str,",
        "    pub label: &'static str,",
        "    pub default_variant_id: &'static str,",
        "    pub variants: &'static [FontVariantSpec],",
        "}",
        "",
        "pub const FONT_ASSET_FILES: &[&str] = &[",
    ]
    for rel in sorted(set(asset_rel_paths)):
        lines.append(f"    {rust_str(rel)},")
    lines.append("];")
    lines.append("")
    lines.append("pub const GENERATED_FONTS: &[FontFamilySpec] = &[")

    for fam in rust_families:
        lines.append("    FontFamilySpec {")
        lines.append(f"        id: {rust_str(fam['id'])},")
        lines.append(f"        label: {rust_str(fam['label'])},")
        lines.append(f"        default_variant_id: {rust_str(fam['default_variant_id'])},")
        lines.append("        variants: &[")
        for v in fam["variants"]:
            lines.append("            FontVariantSpec {")
            lines.append(f"                id: {rust_str(v['id'])},")
            lines.append(f"                label: {rust_str(v['label'])},")
            lines.append(f"                gpui_family: {rust_str(v['gpui_family'])},")
            lines.append(f"                weight: {v['weight']},")
            lines.append(f"                italic: {'true' if v['italic'] else 'false'},")
            lines.append("            },")
        lines.append("        ],")
        lines.append("    },")

    lines.append("];")
    lines.append("")

    OUT_RS.write_text("\n".join(lines), encoding="utf-8")
    total_variants = sum(len(f["variants"]) for f in rust_families)
    print(
        f"Prepared {len(rust_families)} font families "
        f"({total_variants} variants, {len(asset_rel_paths)} font files) into {OUT_RS}"
    )


if __name__ == "__main__":
    main()
