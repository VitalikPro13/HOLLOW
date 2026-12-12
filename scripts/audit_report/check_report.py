#!/usr/bin/env python3
"""Check that the security review lists advisories only and that its counts agree.

The report is hand-written Markdown, so its headline tables, the findings table (section 4),
the per-finding entries (section 5), the "Published advisories" list and the per-release
review records (reports/shipped/security/reviews/) can drift apart. build_audit_report.sh
runs this first and builds no PDF while it fails.

    python3 scripts/audit_report/check_report.py [report.md] [reviews_dir]
"""
import collections
import os
import re
import sys

SEVERITIES = ["Critical", "High", "Medium", "Low", "Info"]
CLASSES = ["C", "A", "P", "S"]
REVIEW_ID = r"R-\d+\.\d+\.\d+-\d{2,}"


def section(lines, start, stop_prefixes):
    i = lines.index(start)
    out = []
    for line in lines[i + 1:]:
        if any(line.startswith(p) for p in stop_prefixes):
            break
        out.append(line)
    return out


def table_rows(lines):
    """Data rows of every Markdown table in `lines`, as lists of stripped cells."""
    rows = []
    for line in lines:
        if not line.startswith("|") or re.match(r"^\|[-| ]+\|$", line):
            continue
        rows.append([c.strip() for c in line.strip().strip("|").split("|")])
    return rows


def as_int(cell, where, errors):
    try:
        return int(cell)
    except ValueError:
        errors.append(f"{where}: '{cell}' is not a number")
        return 0


def check(report_path, reviews_dir):
    errors = []
    lines = open(report_path, encoding="utf-8").read().split("\n")

    # Section 4: every number once, advisories with a severity and a class.
    advisories = {}
    caught = {}
    seen = []
    for row in table_rows(section(lines, "## 4. Findings table", ["## 5."])):
        m = re.match(r"^HOL-SEC-(\d+)(?: to (\d+))?$", row[0])
        if not m:
            continue
        first, last = int(m.group(1)), int(m.group(2) or m.group(1))
        seen.extend(range(first, last + 1))
        if len(row) != 6:
            errors.append(f"section 4: {row[0]} has {len(row)} cells, not 6")
            continue
        _, title, sev, cls, status, _fixed = row
        if status == "Fixed":
            if sev not in SEVERITIES or cls not in CLASSES:
                errors.append(f"section 4: {row[0]} has severity '{sev}' class '{cls}'")
            advisories[first] = (sev, cls)
        elif status == "Not an advisory":
            rid = re.search(REVIEW_ID, title)
            if not rid:
                errors.append(f"section 4: {row[0]} is not an advisory but names no review record id")
            else:
                caught[first] = rid.group(0)
        elif title.startswith("Not used") or status in ("Reserved",) or title == "Reserved":
            pass
        else:
            errors.append(f"section 4: {row[0]} has status '{status}'")
    dupes = [n for n, k in collections.Counter(seen).items() if k > 1]
    if dupes:
        errors.append(f"section 4: numbers listed twice: {sorted(dupes)}")
    if seen:
        missing = sorted(set(range(1, max(seen) + 1)) - set(seen))
        if missing:
            errors.append(f"section 4: numbers missing: {missing}")
    total = len(advisories)

    # Section 5: one entry per advisory, none for a catch before release.
    entries = set()
    for line in section(lines, "## 5. Findings", ["## 6."]):
        m = re.match(r"^### HOL-SEC-(\d+): ", line)
        if m:
            entries.add(int(m.group(1)))
    for n in sorted(set(advisories) - entries):
        errors.append(f"section 5: advisory HOL-SEC-{n:03d} has no entry")
    for n in sorted(entries - set(advisories)):
        errors.append(f"section 5: HOL-SEC-{n:03d} has an entry but is not an advisory")

    # Section 1: the published list is exactly the advisories, and no list of catches.
    published = set()
    for row in table_rows(section(lines, "### Published advisories", ["### ", "## "])):
        m = re.match(r"^HOL-SEC-(\d+)$", row[0])
        if m:
            published.add(int(m.group(1)))
    if published != set(advisories):
        extra = sorted(published - set(advisories))
        lost = sorted(set(advisories) - published)
        errors.append(f"published advisories: listed but not advisories {extra}, advisories not listed {lost}")
    if "### Caught before release" in lines:
        tail = section(lines, "### Caught before release", ["### ", "## "])
        if any(re.match(r"^\| HOL-SEC-\d+ \|", l) for l in tail):
            errors.append("caught before release: lists findings; they belong in the review records")
        if "reports/shipped/security/reviews/" not in "\n".join(tail):
            errors.append("caught before release: no pointer to reports/shipped/security/reviews/")
    else:
        errors.append("section 1: no 'Caught before release' pointer to the review records")

    # Headline numbers agree with section 4.
    head = section(lines, "### Headline numbers", ["### "])
    text = " ".join(head)
    m = re.search(r"This edition reports (\d+) advisories", text)
    if not m or int(m.group(1)) != total:
        errors.append(f"headline: says {m.group(1) if m else 'no count'} advisories, section 4 has {total}")
    by_sev = collections.Counter(s for s, _ in advisories.values())
    by_cell = collections.Counter(advisories.values())
    by_cls = collections.Counter(c for _, c in advisories.values())
    rows = table_rows(head)
    sev_table = [r for r in rows if len(r) == 2 and r[0] in SEVERITIES + ["Total"]]
    grid = [r for r in rows if len(r) == 6 and r[0] in SEVERITIES + ["Total"]]
    shipped = [r for r in rows if len(r) == 7 and r[0] != "Fixed in"]
    if not sev_table or not grid or not shipped:
        errors.append("headline: severity, severity by class or fixed-in table missing")
    for r in sev_table:
        want = total if r[0] == "Total" else by_sev[r[0]]
        if as_int(r[1], f"headline {r[0]}", errors) != want:
            errors.append(f"headline severity table: {r[0]} = {r[1]}, section 4 has {want}")
    for r in grid:
        for c, cell in zip(CLASSES + ["Total"], r[1:]):
            if r[0] == "Total":
                want = total if c == "Total" else by_cls[c]
            else:
                want = by_sev[r[0]] if c == "Total" else by_cell[(r[0], c)]
            if as_int(cell, f"headline grid {r[0]}/{c}", errors) != want:
                errors.append(f"headline severity by class: {r[0]}/{c} = {cell}, section 4 has {want}")
    body = [r for r in shipped if r[0] != "Total"]
    totals = [r for r in shipped if r[0] == "Total"]
    for r in body:
        nums = [as_int(c, f"fixed-in {r[0]}", errors) for c in r[1:]]
        if nums[0] != sum(nums[1:]):
            errors.append(f"fixed-in table: {r[0]} counts {nums[0]} but its severities add to {sum(nums[1:])}")
    if totals:
        for k, name in enumerate(["Total"] + SEVERITIES, 1):
            col = sum(as_int(r[k], "fixed-in", errors) for r in body)
            want = total if name == "Total" else by_sev[name]
            if col != want or as_int(totals[0][k], "fixed-in total", errors) != want:
                errors.append(f"fixed-in table: {name} column adds to {col}, total row says {totals[0][k]}, section 4 has {want}")

    # Review records: every catch named in section 4 is a row of its release's record.
    recorded = {}
    counts = {}
    if not os.path.isdir(reviews_dir):
        errors.append(f"review records: {reviews_dir} missing")
    else:
        for name in sorted(os.listdir(reviews_dir)):
            m = re.match(r"^(\d+\.\d+\.\d+)\.md$", name)
            if not m:
                continue
            version = m.group(1)
            n = 0
            for row in table_rows(open(os.path.join(reviews_dir, name), encoding="utf-8").read().split("\n")):
                if not re.match(f"^{REVIEW_ID}$", row[0]):
                    continue
                n += 1
                if not row[0].startswith(f"R-{version}-"):
                    errors.append(f"review record {name}: {row[0]} names another release")
                if row[0] in recorded:
                    errors.append(f"review record {name}: {row[0]} appears twice")
                old = re.search(r"HOL-SEC-(\d+)", row[-1])
                recorded[row[0]] = int(old.group(1)) if old else None
            counts[version] = n
        index = os.path.join(reviews_dir, "README.md")
        if os.path.exists(index):
            for row in table_rows(open(index, encoding="utf-8").read().split("\n")):
                m = re.match(r"^\[(\d+\.\d+\.\d+)\]", row[0])
                if m and counts.get(m.group(1)) != as_int(row[-1], f"review index {m.group(1)}", errors):
                    errors.append(f"review index: {m.group(1)} says {row[-1]}, its record has {counts.get(m.group(1))}")
        else:
            errors.append("review records: README.md missing")
    for n, rid in sorted(caught.items()):
        if recorded.get(rid) != n:
            errors.append(f"HOL-SEC-{n:03d}: section 4 names {rid}, which is not its row in the review records")
    for rid, n in sorted(recorded.items()):
        if n is not None and caught.get(n) != rid:
            errors.append(f"{rid}: links HOL-SEC-{n:03d}, which section 4 does not list as that catch")

    return errors, total, len(caught)


def main():
    root = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
    report = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
        root, "reports/shipped/security/INTERNAL_SECURITY_REVIEW.md")
    reviews = sys.argv[2] if len(sys.argv) > 2 else os.path.join(
        os.path.dirname(os.path.abspath(report)), "reviews")
    errors, total, caught = check(report, reviews)
    for e in errors:
        print(f"check_report: {e}", file=sys.stderr)
    if errors:
        sys.exit(1)
    print(f"check_report: OK, {total} advisories; {caught} earlier numbers in the review records")


if __name__ == "__main__":
    main()
