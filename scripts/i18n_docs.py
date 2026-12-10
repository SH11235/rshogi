#!/usr/bin/env python3
"""利用者向け文書の訳を日本語の原文と照合する。

訳文の冒頭には、訳した時点の原文の git blob id を `i18n-source: <id>` で残す。
原文がその後に変わった訳は「古い訳」として warning で知らせ、失敗にはしない
(日本語の文書の更新を訳の追従で止めないため)。対象の原文は docs/i18n/targets.txt。

使い方:
  scripts/i18n_docs.py check [--strict]   # 訳の欠け・冒頭の行の欠けは失敗、古い訳は warning
  scripts/i18n_docs.py stamp FILE...      # 訳文の i18n-source を今の原文の blob id に書き換える
  scripts/i18n_docs.py verify FILE...     # コードブロック・見出し・表・リンクの形を原文と比べる
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGETS = ROOT / "docs/i18n/targets.txt"
LANGS = ["en", "zh-CN", "zh-TW"]
LANG_LABELS = {"ja": "日本語", "en": "English", "zh-CN": "简体中文", "zh-TW": "繁體中文"}
MARKER_RE = re.compile(r"i18n-source: ([0-9a-f]{40})")


def load_targets() -> list[str]:
    lines = TARGETS.read_text(encoding="utf-8").splitlines()
    return [l.strip() for l in lines if l.strip() and not l.lstrip().startswith("#")]


def translated_path(source: str, lang: str) -> str:
    # docs/a.toml.example -> docs/a.en.toml.example (言語は最初の拡張子の前に入れる)
    head, name = os.path.split(source)
    stem, dot, rest = name.partition(".")
    return os.path.join(head, f"{stem}.{lang}{dot}{rest}")


def source_of(path: str) -> tuple[str, str] | None:
    head, name = os.path.split(path)
    parts = name.split(".")
    if len(parts) >= 3 and parts[1] in LANGS:
        return os.path.join(head, ".".join([parts[0]] + parts[2:])), parts[1]
    return None


def blob_id(path: str) -> str:
    out = subprocess.run(
        ["git", "hash-object", "--", path], cwd=ROOT, check=True, capture_output=True, text=True
    )
    return out.stdout.strip()


def switch_line(source: str, lang: str) -> str:
    name = os.path.basename(source)
    items = []
    for code in ["ja"] + LANGS:
        label = LANG_LABELS[code]
        if code == lang:
            items.append(f"**{label}**")
        else:
            target = name if code == "ja" else os.path.basename(translated_path(source, code))
            items.append(f"[{label}]({target})")
    return " | ".join(items)


def is_markdown(path: str) -> bool:
    return path.endswith(".md")


def head_lines(path: Path, n: int = 5) -> list[str]:
    return path.read_text(encoding="utf-8").splitlines()[:n]


def annotate(level: str, path: str, msg: str) -> None:
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print(f"::{level} file={path}::{msg}")
    else:
        print(f"{level}: {path}: {msg}")


def cmd_check(strict: bool) -> int:
    errors = 0
    stale: list[tuple[str, str, str, str]] = []
    for source in load_targets():
        src = ROOT / source
        if not src.is_file():
            annotate("error", source, "listed in docs/i18n/targets.txt but missing")
            errors += 1
            continue
        current = blob_id(source)
        if is_markdown(source) and switch_line(source, "ja") not in head_lines(src):
            annotate("error", source, f"language switch line missing: {switch_line(source, 'ja')}")
            errors += 1
        for lang in LANGS:
            tpath = translated_path(source, lang)
            tfile = ROOT / tpath
            if not tfile.is_file():
                annotate("error", tpath, f"translation of {source} missing")
                errors += 1
                continue
            head = head_lines(tfile)
            m = next((MARKER_RE.search(l) for l in head if MARKER_RE.search(l)), None)
            if m is None:
                annotate("error", tpath, "i18n-source marker missing in the first lines")
                errors += 1
                continue
            if is_markdown(source) and switch_line(source, lang) not in head:
                annotate("error", tpath, f"language switch line missing: {switch_line(source, lang)}")
                errors += 1
            if m.group(1) != current:
                stale.append((tpath, source, m.group(1), current))
    for tpath, source, old, new in stale:
        annotate(
            "warning",
            tpath,
            f"source {source} changed since translation; see `git diff {old[:12]} {new[:12]}`",
        )
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary and stale:
        with open(summary, "a", encoding="utf-8") as f:
            f.write("## Stale translations\n\n| translation | source diff |\n|---|---|\n")
            for tpath, _source, old, new in stale:
                f.write(f"| `{tpath}` | `git diff {old[:12]} {new[:12]}` |\n")
    print(f"{len(load_targets())} sources, {errors} errors, {len(stale)} stale translations")
    if errors:
        return 1
    return 1 if strict and stale else 0


def cmd_stamp(paths: list[str]) -> int:
    for p in paths:
        rel = os.path.relpath(Path(p).resolve(), ROOT)
        found = source_of(rel)
        if found is None:
            print(f"error: {rel} is not a translation (X.<lang>.ext)", file=sys.stderr)
            return 1
        source, _lang = found
        tfile = ROOT / rel
        text = tfile.read_text(encoding="utf-8")
        new_text, n = MARKER_RE.subn(f"i18n-source: {blob_id(source)}", text, count=1)
        if n == 0:
            print(f"error: {rel} has no i18n-source marker", file=sys.stderr)
            return 1
        tfile.write_text(new_text, encoding="utf-8")
    return 0


FENCE_RE = re.compile(r"^(\s*)(```|~~~)")
LINK_RE = re.compile(r"\]\(([^)\s]+)\)")


def skeleton(text: str) -> dict[str, list[str]]:
    fences, headings, tables, links, code = [], [], [], [], []
    in_code = False
    block: list[str] = []
    for line in text.splitlines():
        if FENCE_RE.match(line):
            if in_code:
                code.append("\n".join(strip_comment(l) for l in block if not l.lstrip().startswith(("#", "//"))))
                block = []
            fences.append(line.strip())
            in_code = not in_code
            continue
        if in_code:
            block.append(line)
            continue
        if line.startswith("#"):
            headings.append(line.split(" ", 1)[0])
        if line.lstrip().startswith("|"):
            tables.append(str(line.count("|") - line.count("\\|")))
        for target in LINK_RE.findall(line):
            links.append(normalize_link(target))
    return {"fences": fences, "headings": headings, "table rows": tables, "links": links, "code": code}


TRAILING_COMMENT_RE = re.compile(r"\s+(#|//)\s.*$")


def strip_comment(line: str) -> str:
    # コードブロックのコメントは訳すので、行末のコメントを除いて比べる
    return TRAILING_COMMENT_RE.sub("", line)


def normalize_link(target: str) -> str:
    path, hash_, anchor = target.partition("#")
    found = source_of(path)
    if found:
        path = found[0]
    if path:
        path = os.path.normpath(path)
    # 見出しへのアンカーは訳した見出しから作られ言語ごとに違うので比べない
    return path if path else ("#" if hash_ else "")


def cmd_verify(paths: list[str]) -> int:
    bad = 0
    for p in paths:
        rel = os.path.relpath(Path(p).resolve(), ROOT)
        found = source_of(rel)
        if found is None:
            print(f"error: {rel} is not a translation", file=sys.stderr)
            return 1
        source = found[0]
        src = (ROOT / source).read_text(encoding="utf-8").splitlines()
        tr = (ROOT / rel).read_text(encoding="utf-8").splitlines()
        src_body = "\n".join(l for l in src if not is_header_line(l))
        tr_body = "\n".join(l for l in tr if not is_header_line(l))
        a, b = skeleton(src_body), skeleton(tr_body)
        for key in a:
            if key == "code" and code_matches(a[key], b[key]):
                continue
            if a[key] != b[key]:
                bad += 1
                print(f"{rel}: {key} differ from {source}")
                for i, (x, y) in enumerate(zip(a[key], b[key])):
                    if x != y:
                        print(f"  first difference at #{i}:\n    source: {x[:200]!r}\n    transl: {y[:200]!r}")
                        break
                else:
                    print(f"  count {len(a[key])} vs {len(b[key])}")
    return 1 if bad else 0


def code_matches(src: list[str], tr: list[str]) -> bool:
    # 原文の行に日本語の注釈があれば、その手前までが一致すればよい (注釈は訳す)
    if len(src) != len(tr):
        return False
    for s_block, t_block in zip(src, tr):
        s_lines, t_lines = s_block.splitlines(), t_block.splitlines()
        if len(s_lines) != len(t_lines):
            return False
        for s, t in zip(s_lines, t_lines):
            prefix = re.split(r"[^\x00-\x7f]", s, maxsplit=1)[0]
            if (s if prefix == s else prefix.rstrip()) != (t if prefix == s else t[: len(prefix.rstrip())]):
                return False
    return True


def is_header_line(line: str) -> bool:
    return bool(MARKER_RE.search(line)) or line.startswith(f"[{LANG_LABELS['ja']}]") or line.startswith(
        f"**{LANG_LABELS['ja']}**"
    )


def main(argv: list[str]) -> int:
    if not argv or argv[0] not in {"check", "stamp", "verify"}:
        print(__doc__, file=sys.stderr)
        return 2
    if argv[0] == "check":
        return cmd_check("--strict" in argv[1:])
    if argv[0] == "stamp":
        return cmd_stamp(argv[1:])
    return cmd_verify(argv[1:])


if __name__ == "__main__":
    sys.exit(main(argv=sys.argv[1:]))
