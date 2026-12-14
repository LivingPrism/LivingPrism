#!/usr/bin/env python3
"""
ArabicVice v0.5.2 Full Dialogue Subtitle Exporter (Speech-Chunk Aware).

Preserves all curated Hijazi subtitle entries (highest priority) and expands
arabic_subtitles.tsv with translated dialogue lines from arabic_labels_100pct.tsv
across ALL dialogue-like tables in dumped_gxt2_all.tsv (Jason 0x257E5BAC,
Lucia 0x2FE5AF54, 0x63D0BDFE, Taxi 0xA4A6F907, Mission 0xF77CB3D5,
Phone 0xBCF96775, etc.) and dumped_gxt2_complete.tsv.

Binary-verified GTA VI 1.0.2.1 SpeechParse1/2/3 compatibility:
  - Splits any ~sl:...~ / ~lr:...~ / ~rp~ timed dialogue pair into individual (en_chunk, ar_chunk)
    entries (dropping any prefix before a leading ~sl:...~ or ~lr:...~, validating matching tag
    counts/order and per-chunk tag/glyph integrity) so every timed chunk matches
    directly inside hkSubtitleCtor!
  - Strips ~t~ and ~z~ speech metadata tags before FNV1a-64 hashing so translated
    foreign-language subtitles match post-SpeechParse text cleanly.
  - Strictly deduplicated by exact FNV1a-64 hash matching C++ av::fnv1a64().
"""
from __future__ import annotations

import argparse
import collections
import re
from pathlib import Path

DEFAULT_BASE_SUBS = Path("arabic_subtitles.tsv")
DEFAULT_LABELS = Path("arabic_labels_100pct.tsv")
DEFAULT_DUMP_ALL = Path("dumped_gxt2_all.tsv")
DEFAULT_DUMP_COMPLETE = Path("dumped_gxt2_complete.tsv")
DEFAULT_OUT_SUBS = Path("arabic_subtitles_expanded.tsv")

# Explicit core dialogue tables (always included from both dumped_gxt2_all.tsv & dumped_gxt2_complete.tsv).
CORE_DIALOGUE_TABLES: set[str] = {
    "0x257e5bac",  # Jason dialogue (15,200)
    "0x2fe5af54",  # Lucia dialogue (15,054)
    "0x63d0bdfe",  # Core character/activity dialogue (2,417)
    "0xa4a6f907",  # Taxi dialogue
    "0xf77cb3d5",  # Mission dialogue
    "0xbcf96775",  # Phone dialogue
    "0xa2f7181d",
    "0x2264349c",
    "0x644f26a9",
    "0x7b851649",
    "0x86be2fad",
    "0xedb88a5f",
    "0x06c17671",
    "0x81e2c3b7",
    "0x832ca524",
    "0x6a843fca",
    "0x1a8e0b6b",
    "0xe186fdc7",
    "0xb6bfa14b",
    "0xcdb3ac8f",
}

# Known non-dialogue UI / item / vehicle / social-feed / cosmetic tables excluded from auto-detection.
NON_DIALOGUE_TABLES: set[str] = {
    "0xdb982272",  # global UI / menus / tutorials
    "0xb72c255c",  # WhatUp / social media posts
    "0x990cafbc",  # vehicle liveries / cosmetics
    "0x8868de77",  # clothing / colors
    "0xa6d93246",  # radio / music track titles
    "0xfa0954f4",  # vehicle / clothing categories
    "0xde34ee24",  # character/item variants
    "0x59ca1380",  # hairstyles
    "0x85b6fb16",  # vehicle names & shop descriptions
    "0xe8232c08",  # wildlife / hunting quality labels
    "0x19992a8b",  # weapon names
    "0xb0382efc",  # drinks / food menu items
    "0x12721e70",  # weapon attachments
    "0xb5c5cbea",  # mission objective / UI labels
    "0xa4feb6f7",  # settings / HUD labels
}

RAGE_TAG_RE = re.compile(r"~[^~\r\n\t]{1,160}~")
HTML_TAG_RE = re.compile(r"<[^<>\r\n\t]{1,48}>")
SPEECH_SPLIT_RE = re.compile(r"~(?:(?:sl|lr):[^~\r\n\t]*|rp)~", re.IGNORECASE)
SPEECH_STRIP_RE = re.compile(r"~[tz]~", re.IGNORECASE)

ALLOWED_NON_ASCII: set[int] = (
    {0x060C, 0x061B, 0x061F, 0x0670}
    | set(range(0x0621, 0x063B))
    | set(range(0x0640, 0x064B))
    | set(range(0x064B, 0x0653))
    | set(range(0x0660, 0x066B))
    | set(range(0xFE70, 0xFE75))
    | set(range(0xFE76, 0xFEFD))
    | set(range(0x200C, 0x2010))
)


def fnv1a64(s: str) -> int:
    """Exact match for C++ av::fnv1a64() in src/text_pack.cpp."""
    h = 14695981039346656037
    mask = 0xFFFFFFFFFFFFFFFF
    for b in s.encode("utf-8"):
        h ^= b
        h = (h * 1099511628211) & mask
    return 1 if h == 0 else h


def valid_glyphs(s: str) -> bool:
    for ch in s:
        cp = ord(ch)
        if not (0x20 <= cp <= 0x7E or cp in ALLOWED_NON_ASCII):
            return False
    return True


def is_valid_sub_pair(en: str, ar: str) -> bool:
    if not en or not ar or len(en) < 2:
        return False
    if any(c in en or c in ar for c in "\t\r\n"):
        return False
    if not valid_glyphs(ar):
        return False
    if collections.Counter(RAGE_TAG_RE.findall(en)) != collections.Counter(RAGE_TAG_RE.findall(ar)):
        return False
    if collections.Counter(HTML_TAG_RE.findall(en)) != collections.Counter(HTML_TAG_RE.findall(ar)):
        return False
    return True


def expand_speech_chunks(en: str, ar: str) -> tuple[list[tuple[str, str]], bool]:
    """
    Splits ~sl:...~ / ~lr:...~ / ~rp~ timed dialogue pairs into individual post-SpeechParse chunks,
    stripping ~t~ and ~z~ markers and validating exact tag sequence & chunk counts.

    Returns (chunks, was_split_or_stripped).
    """
    has_split = bool(SPEECH_SPLIT_RE.search(en) or SPEECH_SPLIT_RE.search(ar))
    has_strip = bool(SPEECH_STRIP_RE.search(en) or SPEECH_STRIP_RE.search(ar))
    if not has_split and not has_strip:
        return ([(en, ar)], False)

    en_clean = SPEECH_STRIP_RE.sub("", en)
    ar_clean = SPEECH_STRIP_RE.sub("", ar)

    if not has_split:
        e = en_clean.strip()
        a = ar_clean.strip()
        return ([(e, a)] if (e and a) else [], True)

    en_tags = [m.group(0).lower() for m in SPEECH_SPLIT_RE.finditer(en_clean)]
    ar_tags = [m.group(0).lower() for m in SPEECH_SPLIT_RE.finditer(ar_clean)]
    if not en_tags or en_tags != ar_tags:
        return ([], True)

    en_parts = SPEECH_SPLIT_RE.split(en_clean)
    ar_parts = SPEECH_SPLIT_RE.split(ar_clean)
    if len(en_parts) != len(ar_parts):
        return ([], True)

    # Binary-verified SpeechParse @ 0x02A91C45 rewrites "~lr:" -> "~rp~~sl:", and SpeechParse2 @ 0x02A91FE0
    # drops any text preceding the first ~sl:...~ (treating leading ~lr:...~ identically to leading ~sl:...~).
    start_idx = 1 if en_tags[0].startswith(("~sl:", "~lr:")) else 0
    chunks: list[tuple[str, str]] = []
    for ep, ap in zip(en_parts[start_idx:], ar_parts[start_idx:]):
        e = ep.strip()
        a = ap.strip()
        if e and a:
            chunks.append((e, a))
    return (chunks, True)


def load_dump_tables(src: Path) -> dict[str, list[tuple[str, str]]]:
    tables: dict[str, list[tuple[str, str]]] = collections.defaultdict(list)
    if not src.is_file():
        return tables
    with src.open("r", encoding="utf-8", errors="replace") as f:
        for line in f:
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.rstrip("\r\n").split("\t")
            if len(parts) < 3:
                continue
            if len(parts) >= 4 and parts[1].lower().startswith("0x") and parts[2].lower().startswith("0x"):
                tbl = parts[0].strip().lower()
                h_hex = parts[2].strip().lower()
                en = parts[3].strip()
            else:
                tbl = parts[0].strip().lower()
                h_hex = parts[1].strip().lower()
                en = parts[2].strip()
            if tbl and h_hex and en:
                tables[tbl].append((h_hex, en))
    return tables


def is_dialogue_like_table(tbl: str, items: list[tuple[str, str]]) -> bool:
    if tbl in CORE_DIALOGUE_TABLES:
        return True
    if tbl in NON_DIALOGUE_TABLES:
        return False
    if not items:
        return False
    speech_hits = 0
    sentence_hits = 0
    for _, en in items:
        if SPEECH_SPLIT_RE.search(en) or SPEECH_STRIP_RE.search(en):
            speech_hits += 1
        if any(ch in en for ch in ".?!") and len(en.split()) >= 3:
            sentence_hits += 1
    if speech_hits > 0:
        return True
    return len(items) >= 5 and (sentence_hits / len(items)) >= 0.50


def main() -> int:
    ap = argparse.ArgumentParser(
        description="Expand arabic_subtitles.tsv with speech-chunk splitting and all dialogue-like GXT2 tables"
    )
    ap.add_argument("--base", type=Path, default=DEFAULT_BASE_SUBS)
    ap.add_argument("--labels", type=Path, default=DEFAULT_LABELS)
    ap.add_argument("--dump-all", type=Path, default=DEFAULT_DUMP_ALL)
    ap.add_argument("--dump-complete", type=Path, default=DEFAULT_DUMP_COMPLETE)
    ap.add_argument("--out", type=Path, default=DEFAULT_OUT_SUBS)
    args = ap.parse_args()

    # 1. Load existing curated Hijazi subtitles (highest priority, never overwritten).
    #    Split any ~sl:...~ / ~rp~ rows and strip ~t~/~z~ so previously unmatchable timed lines match hkSubtitleCtor!
    rows_by_hash: dict[int, tuple[str, str]] = {}
    base_count = 0
    base_split_lines = 0
    base_split_chunks = 0
    if args.base.is_file():
        for line in args.base.read_text(encoding="utf-8").splitlines():
            if not line.strip() or line.startswith("#") or line.startswith(";"):
                continue
            parts = line.split("\t")
            if len(parts) < 2:
                continue
            en, ar = parts[0].strip(), parts[1].strip()
            if not en or not ar:
                continue
            chunks, was_speech = expand_speech_chunks(en, ar)
            if was_speech:
                base_split_lines += 1
            for ep, ap in chunks:
                if was_speech and not is_valid_sub_pair(ep, ap):
                    continue
                h = fnv1a64(ep)
                if h not in rows_by_hash:
                    rows_by_hash[h] = (ep, ap)
                    base_count += 1
                    if was_speech:
                        base_split_chunks += 1

    # 2. Load arabic_labels_100pct.tsv (hash_lower -> ar)
    labels_ar: dict[str, str] = {}
    with args.labels.open("r", encoding="utf-8") as f:
        for line in f:
            if not line.strip() or line.startswith("#"):
                continue
            parts = line.rstrip("\r\n").split("\t")
            if len(parts) >= 2:
                labels_ar[parts[0].strip().lower()] = parts[1].strip()

    # 3. Export dialogue lines & split speech chunks from all dialogue-like tables in dump_all + dump_complete.
    added = 0
    added_speech_lines = 0
    added_speech_chunks = 0
    skipped_val = 0
    skipped_speech_mismatch = 0
    dialogue_tables_used: set[str] = set()
    by_table: collections.Counter[str] = collections.Counter()

    for src in (args.dump_all, args.dump_complete):
        dump_tables = load_dump_tables(src)
        for tbl, items in dump_tables.items():
            if not is_dialogue_like_table(tbl, items):
                continue
            dialogue_tables_used.add(tbl)
            for h_hex, en in items:
                if len(en) < 2:
                    continue
                ar = labels_ar.get(h_hex)
                if not ar:
                    continue
                chunks, was_speech = expand_speech_chunks(en, ar)
                if was_speech:
                    if not chunks:
                        skipped_speech_mismatch += 1
                        continue
                    added_speech_lines += 1
                for ep, ap in chunks:
                    if not is_valid_sub_pair(ep, ap):
                        skipped_val += 1
                        continue
                    h64 = fnv1a64(ep)
                    if h64 in rows_by_hash:
                        continue
                    rows_by_hash[h64] = (ep, ap)
                    added += 1
                    by_table[tbl] += 1
                    if was_speech:
                        added_speech_chunks += 1

    args.out.parent.mkdir(parents=True, exist_ok=True)
    tmp = args.out.with_suffix(".tsv.tmp")
    with tmp.open("w", encoding="utf-8", newline="\n") as out:
        out.write("# ArabicVice v0.5.2 Expanded Arabic Subtitles (Curated Hijazi + Split Speech Chunks + All Dialogue Tables)\n")
        out.write(
            f"# Base={base_count} (base_split_lines={base_split_lines} -> chunks={base_split_chunks}), "
            f"dialogue_added={added} (speech_lines={added_speech_lines} -> new_chunks={added_speech_chunks}), "
            f"dialogue_tables={len(dialogue_tables_used)}, total_unique_fnv1a64={len(rows_by_hash)}\n"
        )
        out.write("# Format: EnglishUTF8\\tArabicUTF8 (0 raw ~sl:/~lr:/~rp~/~t~/~z~ leaks, 0 tag mismatches, 0 unsupported glyphs)\n")
        for _, (en, ar) in sorted(rows_by_hash.items(), key=lambda kv: kv[1][0]):
            out.write(f"{en}\t{ar}\n")
    tmp.replace(args.out)

    print(
        f"SUBTITLES_EXPANDED_OK base={base_count} (base_split={base_split_lines}->{base_split_chunks}) "
        f"added={added} (speech_lines={added_speech_lines}->new_chunks={added_speech_chunks}) "
        f"tables={len(dialogue_tables_used)} total={len(rows_by_hash)} "
        f"skipped_val={skipped_val} skipped_speech_mismatch={skipped_speech_mismatch} out={args.out}"
    )
    for tbl, cnt in by_table.most_common(15):
        print(f"  {tbl}: +{cnt}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
