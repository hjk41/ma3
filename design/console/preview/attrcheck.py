"""Compare behaviour-bearing attributes between two template trees.

Usage: python3 attrcheck.py <old_templates_dir> <new_templates_dir> file.html...
Reports, per file, attributes present in the old template but missing in the new one:
form actions/methods, hx-* attributes, data-copy/data-confirm, input/select/textarea/button names
(with values for hidden/submit), ids, and every i18n key referenced.
"""
import re
import sys
from collections import Counter

ATTR = re.compile(r'\b(action|method|hx-[a-z-]+|data-copy|data-confirm|id|for|name|required|pattern|maxlength|type)="([^"]*)"')
KEY = re.compile(r't\.t\("([^"]+)"\)')
TAG = re.compile(r"<(form|input|select|textarea|button|option|a)\b[^>]*>", re.S)


def facts(text):
    out = Counter()
    for m in TAG.finditer(text):
        tag = m.group(0)
        kind = m.group(1)
        attrs = dict(ATTR.findall(tag))
        if kind == "form":
            out[f"form action={attrs.get('action', '')} method={attrs.get('method', '')}"] += 1
        for k, v in attrs.items():
            if k.startswith("hx-") or k in ("data-copy", "data-confirm"):
                out[f"{kind} {k}={v}"] += 1
        if kind in ("input", "select", "textarea", "button") and "name" in attrs:
            val = re.search(r'\bvalue="([^"]*)"', tag)
            typ = attrs.get("type", "")
            show_val = typ in ("hidden", "submit", "checkbox", "radio") or kind == "button"
            out[f"{kind} name={attrs['name']}" + (f" value={val.group(1)}" if val and show_val else "")] += 1
            for k in ("required", "pattern", "maxlength"):
                if k in attrs:
                    out[f"{kind} name={attrs['name']} {k}={attrs[k]}"] += 1
        if kind == "option":
            val = re.search(r'\bvalue="([^"]*)"', tag)
            if val:
                out[f"option value={val.group(1)}"] += 1
        if kind == "a":
            href = re.search(r'\bhref="([^"]*)"', tag)
            if href and not href.group(1).startswith("#"):
                out[f"a href={href.group(1)}"] += 1
    for m in re.finditer(r'\bid="([^"]+)"', text):
        out[f"id={m.group(1)}"] += 1
    for k in KEY.findall(text):
        out[f"i18n {k}"] += 0 or 1
    for cond in re.findall(r"{%\s*if\s+([^%]+?)\s*%}", text):
        out[f"if {cond.strip()}"] += 1
    return out


def main():
    old_dir, new_dir, *files = sys.argv[1:]
    bad = 0
    for f in files:
        try:
            old = open(f"{old_dir}/{f}").read()
        except FileNotFoundError:
            continue
        new = open(f"{new_dir}/{f}").read()
        a, b = facts(old), facts(new)
        missing = sorted(k for k in a if b[k] == 0)
        if missing:
            bad += 1
            print(f"== {f}: {len(missing)} missing")
            for k in missing:
                print("   -", k)
        else:
            print(f"== {f}: ok")
        styles = re.findall(r'style="', new)
        if styles:
            print(f"   ! {len(styles)} inline style attributes")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
