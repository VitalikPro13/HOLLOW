#!/usr/bin/env python3
"""Tests for check_report.py: the real report passes, and each kind of drift fails it.

    python3 scripts/audit_report/check_report_test.py
"""
import os
import re
import shutil
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, "..", ".."))
SECURITY = os.path.join(ROOT, "reports", "shipped", "security")
sys.path.insert(0, HERE)
import check_report  # noqa: E402


class CheckReport(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp(prefix="check_report_")
        self.report = os.path.join(self.dir, "report.md")
        self.reviews = os.path.join(self.dir, "reviews")
        shutil.copy(os.path.join(SECURITY, "INTERNAL_SECURITY_REVIEW.md"), self.report)
        shutil.copytree(os.path.join(SECURITY, "reviews"), self.reviews)

    def tearDown(self):
        shutil.rmtree(self.dir)

    def edit(self, path, old, new, count=1):
        text = open(path, encoding="utf-8").read()
        self.assertIn(old, text)
        open(path, "w", encoding="utf-8").write(text.replace(old, new, count))

    def errors(self):
        return check_report.check(self.report, self.reviews)[0]

    def fails_with(self, needle):
        errors = self.errors()
        self.assertTrue(any(needle in e for e in errors), f"no '{needle}' in {errors}")

    def test_the_report_as_committed_passes(self):
        errors, total, caught = check_report.check(self.report, self.reviews)
        self.assertEqual(errors, [])
        self.assertEqual((total, caught), (270, 26))

    def test_a_severity_changed_in_section_4_breaks_the_headline(self):
        self.edit(self.report, "| HOL-SEC-310 | A HEIF image sequence's item list was freed and its Exif left behind | Info | P | Fixed |",
                  "| HOL-SEC-310 | A HEIF image sequence's item list was freed and its Exif left behind | Low | P | Fixed |")
        self.fails_with("headline severity table: Info")

    def test_an_advisory_without_its_entry_fails(self):
        self.edit(self.report, "### HOL-SEC-310: ", "### Gone 310: ")
        self.fails_with("advisory HOL-SEC-310 has no entry")

    def test_an_entry_for_a_catch_before_release_fails(self):
        self.edit(self.report, "## 6. ", "### HOL-SEC-034: An old destroy notice\n\nText.\n\n## 6. ")
        self.fails_with("HOL-SEC-034 has an entry but is not an advisory")

    def test_a_catch_listed_again_in_section_1_fails(self):
        self.edit(self.report, "### Caught before release\n",
                  "### Caught before release\n\n| ID | Title |\n|---|---|\n| HOL-SEC-034 | An old destroy notice |\n")
        self.fails_with("lists findings")

    def test_the_pointer_to_the_review_records_is_required(self):
        text = open(self.report, encoding="utf-8").read()
        start = text.index("### Caught before release")
        end = text.index("## 2. Scope")
        cut = text[start:end].replace("reports/shipped/security/reviews/", "elsewhere")
        open(self.report, "w", encoding="utf-8").write(text[:start] + cut + text[end:])
        self.fails_with("no pointer")

    def test_a_catch_made_an_advisory_again_fails(self):
        self.edit(self.report, "| HOL-SEC-034 | Caught before release (review record R-0.12.0-01) | | | Not an advisory | |",
                  "| HOL-SEC-034 | An old destroy notice | Low | C | Fixed | 0.12.0 |")
        self.fails_with("advisories not listed [34]")

    def test_a_wrong_headline_count_fails(self):
        self.edit(self.report, "This edition reports 270 advisories", "This edition reports 296 advisories")
        self.fails_with("says 296 advisories")

    def test_a_fixed_in_row_that_does_not_add_up_fails(self):
        self.edit(self.report, "| 0.14.4 | 16 | 0 | 0 | 6 | 10 | 0 |", "| 0.14.4 | 16 | 0 | 0 | 6 | 11 | 0 |")
        self.fails_with("0.14.4 counts 16")

    def test_a_number_missing_from_section_4_fails(self):
        text = open(self.report, encoding="utf-8").read()
        text = re.sub(r"\n\| HOL-SEC-289 \|[^\n]*\| Fixed \|[^\n]*", "", text, count=1)
        open(self.report, "w", encoding="utf-8").write(text)
        self.fails_with("numbers missing: [289]")

    def test_section_4_and_the_review_record_must_name_the_same_id(self):
        self.edit(os.path.join(self.reviews, "0.15.0.md"), "| R-0.15.0-02 |", "| R-0.15.0-03 |")
        self.fails_with("HOL-SEC-287: section 4 names R-0.15.0-02")

    def test_a_record_row_under_another_release_fails(self):
        self.edit(os.path.join(self.reviews, "0.15.0.md"), "| R-0.15.0-01 |", "| R-0.15.1-01 |")
        self.fails_with("names another release")

    def test_the_index_count_must_match_its_record(self):
        self.edit(os.path.join(self.reviews, "README.md"), "| [0.12.1](0.12.1.md) | October 16, 2026 | 5 |",
                  "| [0.12.1](0.12.1.md) | October 16, 2026 | 4 |")
        self.fails_with("review index: 0.12.1 says 4")

    def test_a_new_catch_needs_no_old_number(self):
        with open(os.path.join(self.reviews, "0.15.1.md"), "a", encoding="utf-8") as f:
            f.write("| R-0.15.1-01 | A catch | Low | review | fix abc1234, test a_test |\n")
        self.edit(os.path.join(self.reviews, "README.md"), "| [0.15.1](0.15.1.md) | not yet | 0 |",
                  "| [0.15.1](0.15.1.md) | not yet | 1 |")
        self.assertEqual(self.errors(), [])


if __name__ == "__main__":
    unittest.main()
