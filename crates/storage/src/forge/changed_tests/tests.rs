// SPDX-License-Identifier: AGPL-3.0-only
use super::*;

#[test]
fn rust_reports_removed_skipped_and_changed_tests_but_not_new_ones() {
    let base = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn kept() {
        assert_eq!(1 + 1, 2);
    }

    #[test]
    fn removed_case() {
        assert_eq!(2 + 2, 4);
    }

    #[test]
    fn skipped_case() {
        assert!(true);
    }

    #[test]
    fn changed_case() {
        assert_eq!(sum(1, 2), 3);
    }
}
"#;
    let head = r#"
#[cfg(test)]
mod tests {
    #[test]
    fn kept() {
        assert_eq!(
            1 + 1,
            2
        );
    }

    #[test]
    #[ignore = "flaky on ci"]
    fn skipped_case() {
        assert!(true);
    }

    #[test]
    fn changed_case() {
        assert_eq!(sum(1, 2), 4);
    }

    #[test]
    fn new_case() {
        assert_eq!(3 + 3, 6);
    }
}
"#;
    let memo = "result: done\nstands: Updated math tests.\nnext: Review.\n\n\
            removed_case: replaced by integration suite.\n\
            skipped_case: waiting for fixture update.\n\
            changed_case: rounding changed from 3 to 4.\n";
    let got = diff_file("src/math.rs", base, head, Some(memo));
    assert_eq!(
        got,
        vec![
            ChangedTest {
                change: TestChange::Removed,
                location: "src/math.rs:10".into(),
                test: "tests::removed_case".into(),
                reason: Some("removed_case: replaced by integration suite.".into()),
            },
            ChangedTest {
                change: TestChange::Skipped,
                location: "src/math.rs:14".into(),
                test: "tests::skipped_case".into(),
                reason: Some("skipped_case: waiting for fixture update.".into()),
            },
            ChangedTest {
                change: TestChange::ExpectationChanged,
                location: "src/math.rs:19".into(),
                test: "tests::changed_case".into(),
                reason: Some("changed_case: rounding changed from 3 to 4.".into()),
            },
        ]
    );
    let serialized = serde_json::to_string(&got).unwrap();
    assert!(!serialized.contains("weak"), "{serialized}");
}

#[test]
fn js_python_and_go_skip_new_tests_and_catch_edits() {
    let js_base = "describe('suite', () => {\n  it('old', () => {\n    expect(1).toBe(1);\n  });\n  it('keep', () => {\n    expect(2).toBe(2);\n  });\n});\n";
    let js_head = "describe('suite', () => {\n  it.skip('old', () => {\n    expect(1).toBe(1);\n  });\n  it('keep', () => {\n    expect(2).toBe(2);\n  });\n  it('added', () => {\n    expect(3).toBe(3);\n  });\n});\n";
    let js = diff_file("app.test.ts", js_base, js_head, None);
    assert_eq!(js.len(), 1);
    assert_eq!(js[0].change, TestChange::Skipped);
    assert_eq!(js[0].test, "suite::old");

    let py_base = "def test_old():\n    assert total == 1\n\ndef test_gone():\n    assert True\n";
    let py_head = "def test_old():\n    assert total == 2\n\ndef test_new():\n    assert True\n";
    let py = diff_file("test_math.py", py_base, py_head, None);
    assert_eq!(py.len(), 2);
    assert_eq!(py[0].change, TestChange::ExpectationChanged);
    assert_eq!(py[1].change, TestChange::Removed);

    let go_base = "func TestOld(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
    let go_head = "func TestOld(t *testing.T) {\n\tt.Skip(\"later\")\n\tt.Fatal(\"boom\")\n}\nfunc TestNew(t *testing.T) {\n\tt.Fatal(\"x\")\n}\n";
    let go = diff_file("math_test.go", go_base, go_head, None);
    assert_eq!(go.len(), 1);
    assert_eq!(go[0].change, TestChange::Skipped);
    assert_eq!(go[0].test, "TestOld");

    let life_base = "#[test]\nfn life() {\n    assert_eq!(x as &'a str, \"a  b\");\n}\n";
    let life_head = "#[test]\nfn life() {\n    assert_eq!(\n        x as &'a str,\n        \"a  b\"\n    );\n}\n";
    assert!(diff_file("life.rs", life_base, life_head, None).is_empty());
}

#[test]
fn adjacent_rust_mods_multiline_python_and_go_predicates_are_tracked() {
    let mods_base = "mod first {\n    #[test]\n    fn a() { assert_eq!(1, 1); }\n}\nmod second {\n    #[test]\n    fn b() { assert_eq!(2, 2); }\n}\n";
    let mods_head = "mod second {\n    #[test]\n    fn b() { assert_eq!(2, 2); }\n}\n";
    let mods = diff_file("mods.rs", mods_base, mods_head, None);
    assert_eq!(mods.len(), 1);
    assert_eq!(mods[0].change, TestChange::Removed);
    assert_eq!(mods[0].test, "first::a");

    let py_base = "def test_multi():\n    assert value == (\n        1\n    )\n";
    let py_head = "def test_multi():\n    assert value == (\n        2\n    )\n";
    let py = diff_file("test_multi.py", py_base, py_head, None);
    assert_eq!(py.len(), 1);
    assert_eq!(py[0].change, TestChange::ExpectationChanged);

    let go_base = "func TestPred(t *testing.T) {\n\tif got != 1 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 1 { t.Fatal(single) }\n}\n";
    let go_head = "func TestPred(t *testing.T) {\n\tif got != 2 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 1 { t.Fatal(single) }\n}\n";
    let go = diff_file("pred_test.go", go_base, go_head, None);
    assert_eq!(go.len(), 1);
    assert_eq!(go[0].change, TestChange::ExpectationChanged);
    let go_single_head = "func TestPred(t *testing.T) {\n\tif got != 1 {\n\t\tt.Fatal(got)\n\t}\n\tif single != 2 { t.Fatal(single) }\n}\n";
    let go_single = diff_file("pred_test.go", go_base, go_single_head, None);
    assert_eq!(go_single.len(), 1);
    assert_eq!(go_single[0].change, TestChange::ExpectationChanged);
}

#[test]
fn multiline_go_assertions_multiline_js_calls_and_python_class_skip_are_tracked() {
    let go_base = "func TestMulti(t *testing.T) {\n\trequire.Equal(t,\n\t\t1,\n\t\tgot,\n\t)\n}\n";
    let go_head = "func TestMulti(t *testing.T) {\n\trequire.Equal(t,\n\t\t2,\n\t\tgot,\n\t)\n}\n";
    let go = diff_file("multi_test.go", go_base, go_head, None);
    assert_eq!(go.len(), 1);
    assert_eq!(go[0].change, TestChange::ExpectationChanged);

    let js_base = "test('one', () => {\n  expect(1).toBe(1);\n});\n";
    let js_reformatted = "test(\n  'one',\n  () => {\n    expect(1).toBe(1);\n  }\n);\n";
    assert!(diff_file("app.test.ts", js_base, js_reformatted, None).is_empty());
    let js_changed = "test(\n  'one',\n  () => {\n    expect(1).toBe(2);\n  }\n);\n";
    let js = diff_file("app.test.ts", js_reformatted, js_changed, None);
    assert_eq!(js.len(), 1);
    assert_eq!(js[0].change, TestChange::ExpectationChanged);
    assert_eq!(js[0].test, "one");

    let py_base = "class TestSuite:\n    def test_one(self):\n        assert 1 == 1\n";
    let py_head = "@pytest.mark.skip(reason='later')\nclass TestSuite:\n    def test_one(self):\n        assert 1 == 1\n";
    let py = diff_file("test_suite.py", py_base, py_head, None);
    assert_eq!(py.len(), 1);
    assert_eq!(py[0].change, TestChange::Skipped);
    assert_eq!(py[0].test, "TestSuite::test_one");
}

#[test]
fn utf8_reasons_chained_js_matchers_and_single_quoted_whitespace_are_safe() {
    let base = "test('é', () => {\n  expect(actual).toBe('hello  world');\n});\n";
    let head = "test('é', () => {\n  expect(actual).toBe('hello world');\n});\n";
    let got = diff_file("utf8.test.ts", base, head, Some("café changed"));
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].change, TestChange::ExpectationChanged);
    assert_eq!(got[0].reason, None);

    let chain_base = "test('chain', () => {\n  expect(actual)\n    .toBe(1);\n});\n";
    let chain_head = "test('chain', () => {\n  expect(actual)\n    .toBe(2);\n});\n";
    let chained = diff_file("chain.test.ts", chain_base, chain_head, None);
    assert_eq!(chained.len(), 1);
    assert_eq!(chained[0].change, TestChange::ExpectationChanged);

    let py_base = "def test_ws():\n    assert actual == 'hello  world'\n";
    let py_head = "def test_ws():\n    assert actual == 'hello world'\n";
    let py = diff_file("test_ws.py", py_base, py_head, None);
    assert_eq!(py.len(), 1);
    assert_eq!(py[0].change, TestChange::ExpectationChanged);
}

#[test]
fn js_each_and_expression_callbacks_are_tracked() {
    let each_base = "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(1);\n});\n";
    let each_changed = "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(2);\n});\n";
    let changed = diff_file("each.test.ts", each_base, each_changed, None);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].change, TestChange::ExpectationChanged);
    let removed = diff_file("each.test.ts", each_base, "", None);
    assert_eq!(removed.len(), 1);
    assert_eq!(removed[0].change, TestChange::Removed);
    let skipped = diff_file(
        "each.test.ts",
        each_base,
        "test.skip.each([1, 2])('case %s', (n) => {\n  expect(n).toBe(1);\n});\n",
        None,
    );
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].change, TestChange::Skipped);

    let expr_base = "test('one', () => expect(actual).toBe(1));\n";
    let expr_head = "test('one', () => expect(actual).toBe(2));\n";
    let expr = diff_file("expr.test.ts", expr_base, expr_head, None);
    assert_eq!(expr.len(), 1);
    assert_eq!(expr[0].change, TestChange::ExpectationChanged);
    assert_eq!(expr[0].test, "one");
}

#[test]
fn block_commented_rust_tests_and_python_skipif_changes_are_tracked() {
    let rs_base = "#[test]\nfn commented_out() {\n    assert_eq!(1, 1);\n}\n";
    let rs_head = "/*\n#[test]\nfn commented_out() {\n    assert_eq!(1, 1);\n}\n*/\n";
    let rs = diff_file("blocked.rs", rs_base, rs_head, None);
    assert_eq!(rs.len(), 1);
    assert_eq!(rs[0].change, TestChange::Removed);
    assert_eq!(rs[0].test, "commented_out");

    let py_base =
        "@pytest.mark.skipif(False, reason='later')\ndef test_cond():\n    assert 1 == 1\n";
    let py_head =
        "@pytest.mark.skipif(True, reason='later')\ndef test_cond():\n    assert 1 == 1\n";
    let py = diff_file("test_cond.py", py_base, py_head, None);
    assert_eq!(py.len(), 1);
    assert_eq!(py[0].change, TestChange::Skipped);
    assert_eq!(py[0].test, "test_cond");
    assert!(
        diff_file(
            "test_cond.py",
            py_head,
            "def test_cond():\n    assert 1 == 1\n",
            None
        )
        .is_empty()
    );
}

#[test]
fn block_commented_js_go_tests_only_exclusion_and_trailing_commas() {
    let js_base = "test('kept', () => {\n  expect(1).toBe(1);\n});\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n";
    let js_commented = "test('kept', () => {\n  expect(1).toBe(1);\n});\n/*\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n*/\n";
    let js = diff_file("comment.test.ts", js_base, js_commented, None);
    assert_eq!(js.len(), 1);
    assert_eq!(js[0].change, TestChange::Removed);
    assert_eq!(js[0].test, "gone");

    let go_base = "func TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
    let go_commented = "/*\nfunc TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n*/\n";
    let go = diff_file("comment_test.go", go_base, go_commented, None);
    assert_eq!(go.len(), 1);
    assert_eq!(go[0].change, TestChange::Removed);
    assert_eq!(go[0].test, "TestGone");

    let go_raw_base = "func TestRaw(t *testing.T) {\n\tassert.Equal(t, `\\`, got)\n}\nfunc TestAfter(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
    let go_raw_head = "func TestRaw(t *testing.T) {\n\tassert.Equal(t, `\\`, got)\n}\n/*\nfunc TestAfter(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n*/\n";
    let go_raw = diff_file("raw_test.go", go_raw_base, go_raw_head, None);
    assert_eq!(go_raw.len(), 1);
    assert_eq!(go_raw[0].change, TestChange::Removed);
    assert_eq!(go_raw[0].test, "TestAfter");

    let only_head = "test.only('kept', () => {\n  expect(1).toBe(1);\n});\ntest('gone', () => {\n  expect(2).toBe(2);\n});\n";
    let only = diff_file("only.test.ts", js_base, only_head, None);
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].change, TestChange::Skipped);
    assert_eq!(only[0].test, "gone");

    let suite_base = "describe('a', () => {\n  it('one', () => {\n    expect(1).toBe(1);\n  });\n});\ndescribe('b', () => {\n  it('two', () => {\n    expect(2).toBe(2);\n  });\n});\n";
    let suite_head = "describe.only('a', () => {\n  it('one', () => {\n    expect(1).toBe(1);\n  });\n});\ndescribe('b', () => {\n  it('two', () => {\n    expect(2).toBe(2);\n  });\n});\n";
    let suite = diff_file("suite.test.ts", suite_base, suite_head, None);
    assert_eq!(suite.len(), 1);
    assert_eq!(suite[0].change, TestChange::Skipped);
    assert_eq!(suite[0].test, "b::two");

    let comma_base = "#[test]\nfn comma() {\n    assert_eq!(actual, expected);\n}\n";
    let comma_head =
        "#[test]\nfn comma() {\n    assert_eq!(\n        actual,\n        expected,\n    );\n}\n";
    assert!(diff_file("comma.rs", comma_base, comma_head, None).is_empty());

    let str_base = "#[test]\nfn quoted() {\n    assert_eq!(actual, \"a,)\");\n}\n";
    let str_head = "#[test]\nfn quoted() {\n    assert_eq!(actual, \"a)\");\n}\n";
    let str_diff = diff_file("quoted.rs", str_base, str_head, None);
    assert_eq!(str_diff.len(), 1);
    assert_eq!(str_diff[0].change, TestChange::ExpectationChanged);

    let tuple_base = "def test_tuple():\n    assert value == (1,)\n";
    let tuple_head = "def test_tuple():\n    assert value == (1)\n";
    let tuple_diff = diff_file("test_tuple.py", tuple_base, tuple_head, None);
    assert_eq!(tuple_diff.len(), 1);
    assert_eq!(tuple_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn js_each_tables_rust_cfg_python_docstrings_and_separator_ws() {
    let each_base = "test.each([1, 2])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
    let each_reduced = "test.each([1])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
    let each_diff = diff_file("each_table.test.ts", each_base, each_reduced, None);
    assert_eq!(each_diff.len(), 1);
    assert_eq!(each_diff[0].change, TestChange::ExpectationChanged);
    let each_reformatted =
        "test.each([1,2])('case %s', (n) => {\n  expect(n).toBeGreaterThan(0);\n});\n";
    assert!(diff_file("each_table.test.ts", each_base, each_reformatted, None).is_empty());

    let describe_each_base = "describe.each([1, 2])('suite %s', (n) => {\n  it('checks', () => {\n    expect(n).toBeGreaterThan(0);\n  });\n});\n";
    let describe_each_head = "describe.each([1])('suite %s', (n) => {\n  it('checks', () => {\n    expect(n).toBeGreaterThan(0);\n  });\n});\n";
    let describe_diff = diff_file(
        "suite_each.test.ts",
        describe_each_base,
        describe_each_head,
        None,
    );
    assert_eq!(describe_diff.len(), 1);
    assert_eq!(describe_diff[0].change, TestChange::ExpectationChanged);

    let cfg_base = "#[test]\nfn gated() {\n    assert_eq!(1, 1);\n}\n";
    let cfg_head = "#[cfg(any())]\n#[test]\nfn gated() {\n    assert_eq!(1, 1);\n}\n";
    let cfg_diff = diff_file("cfg.rs", cfg_base, cfg_head, None);
    assert_eq!(cfg_diff.len(), 1);
    assert_eq!(cfg_diff[0].change, TestChange::Skipped);
    assert_eq!(cfg_diff[0].test, "gated");

    let mod_cfg_base = "#[cfg(test)]\nmod tests {\n    #[test]\n    fn inside() {\n        assert_eq!(1, 1);\n    }\n}\n";
    let mod_cfg_head = "#[cfg(any())]\nmod tests {\n    #[test]\n    fn inside() {\n        assert_eq!(1, 1);\n    }\n}\n";
    let mod_cfg_diff = diff_file("mod_cfg.rs", mod_cfg_base, mod_cfg_head, None);
    assert_eq!(mod_cfg_diff.len(), 1);
    assert_eq!(mod_cfg_diff[0].change, TestChange::Skipped);
    assert_eq!(mod_cfg_diff[0].test, "tests::inside");

    let py_base = "def test_doc():\n    assert 1 == 1\n";
    let py_doc = "\"\"\"\ndef test_doc():\n    assert 1 == 1\n\"\"\"\n";
    let py_diff = diff_file("test_doc.py", py_base, py_doc, None);
    assert_eq!(py_diff.len(), 1);
    assert_eq!(py_diff[0].change, TestChange::Removed);
    assert_eq!(py_diff[0].test, "test_doc");

    let sep_base = "#[test]\nfn sep() {\n    assert_eq!(a,b);\n    assert_eq!(a,\"x, y\");\n}\n";
    let sep_head = "#[test]\nfn sep() {\n    assert_eq!(a, b);\n    assert_eq!(a, \"x, y\");\n}\n";
    assert!(diff_file("sep.rs", sep_base, sep_head, None).is_empty());
    let sep_changed =
        "#[test]\nfn sep() {\n    assert_eq!(a, b);\n    assert_eq!(a, \"x,y\");\n}\n";
    let sep_diff = diff_file("sep.rs", sep_base, sep_changed, None);
    assert_eq!(sep_diff.len(), 1);
    assert_eq!(sep_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn python_parametrize_tables_and_duplicate_js_names_are_tracked() {
    let py_base = "@pytest.mark.parametrize('expected', [1, 2])\ndef test_param(expected):\n    assert actual == expected\n";
    let py_reduced = "@pytest.mark.parametrize('expected', [1])\ndef test_param(expected):\n    assert actual == expected\n";
    let py_diff = diff_file("test_param.py", py_base, py_reduced, None);
    assert_eq!(py_diff.len(), 1);
    assert_eq!(py_diff[0].change, TestChange::ExpectationChanged);
    assert_eq!(py_diff[0].test, "test_param");

    let py_multi = "@pytest.mark.parametrize(\n    'expected',\n    [\n        1,\n        2,\n    ],\n)\ndef test_param(expected):\n    assert actual == expected\n";
    assert!(diff_file("test_param.py", py_base, py_multi, None).is_empty());

    let py_cls_base = "@pytest.mark.parametrize('x', [1, 2])\nclass TestP:\n    def test_one(self, x):\n        assert x > 0\n";
    let py_cls_head = "@pytest.mark.parametrize('x', [1])\nclass TestP:\n    def test_one(self, x):\n        assert x > 0\n";
    let py_cls_diff = diff_file("test_cls_param.py", py_cls_base, py_cls_head, None);
    assert_eq!(py_cls_diff.len(), 1);
    assert_eq!(py_cls_diff[0].change, TestChange::ExpectationChanged);

    let dup_base = "test('same', () => {\n  expect(1).toBe(1);\n});\ntest('same', () => {\n  expect(2).toBe(2);\n});\n";
    assert!(diff_file("dup.test.ts", dup_base, dup_base, None).is_empty());

    let dup_del_first = "test('same', () => {\n  expect(2).toBe(2);\n});\n";
    let del_first = diff_file("dup.test.ts", dup_base, dup_del_first, None);
    assert_eq!(del_first.len(), 1);
    assert_eq!(del_first[0].change, TestChange::Removed);
    assert_eq!(del_first[0].location, "dup.test.ts:1");

    let dup_del_second = "test('same', () => {\n  expect(1).toBe(1);\n});\n";
    let del_second = diff_file("dup.test.ts", dup_base, dup_del_second, None);
    assert_eq!(del_second.len(), 1);
    assert_eq!(del_second[0].change, TestChange::Removed);
    assert_eq!(del_second[0].location, "dup.test.ts:4");

    let dup_edit_second = "test('same', () => {\n  expect(1).toBe(1);\n});\ntest('same', () => {\n  expect(2).toBe(3);\n});\n";
    let edit_second = diff_file("dup.test.ts", dup_base, dup_edit_second, None);
    assert_eq!(edit_second.len(), 1);
    assert_eq!(edit_second[0].change, TestChange::ExpectationChanged);
    assert_eq!(edit_second[0].location, "dup.test.ts:4");
}

#[test]
fn rust_raw_strings_and_js_regex_literals_are_handled() {
    let rs_base = "#[test]\nfn disabled() {\n    assert_eq!(1, 1);\n}\n";
    let rs_str = "pub const DISABLED: &str = r#\"\n#[test]\nfn disabled() {\n    assert_eq!(1, 1);\n}\n\"#;\n";
    let rs_diff = diff_file("raw_str.rs", rs_base, rs_str, None);
    assert_eq!(rs_diff.len(), 1);
    assert_eq!(rs_diff[0].change, TestChange::Removed);
    assert_eq!(rs_diff[0].test, "disabled");

    let rs_fixture_head = "#[test]\nfn real() {\n    let s = r#\"\n#[test]\nfn fake() {\n    assert_eq!(1, 1);\n}\n\"#;\n    assert!(!s.is_empty());\n}\n";
    assert_eq!(
        parse_rust(rs_fixture_head)
            .iter()
            .map(|t| t.key.as_str())
            .collect::<Vec<_>>(),
        vec!["real"]
    );

    let js_base = "test('regex', () => {\n  const end = /}/;\n  const cls = /[}/]/g;\n  expect(actual).toBe(1);\n});\n";
    let js_head = "test('regex', () => {\n  const end = /}/;\n  const cls = /[}/]/g;\n  expect(actual).toBe(2);\n});\n";
    let js_diff = diff_file("regex.test.ts", js_base, js_head, None);
    assert_eq!(js_diff.len(), 1);
    assert_eq!(js_diff[0].change, TestChange::ExpectationChanged);

    let js_div_base =
        "test('div', () => {\n  const x = a / b; const y = c / d;\n  expect(x + y).toBe(1);\n});\n";
    let js_div_head =
        "test('div', () => {\n  const x = a / b; const y = c / d;\n  expect(x + y).toBe(2);\n});\n";
    let js_div_diff = diff_file("div.test.ts", js_div_base, js_div_head, None);
    assert_eq!(js_div_diff.len(), 1);
    assert_eq!(js_div_diff[0].change, TestChange::ExpectationChanged);

    let js_pat_base =
        "test('pat', () => {\n  const pat = /foo/*/;\n  expect(actual).toBe(1);\n});\n";
    let js_pat_head =
        "test('pat', () => {\n  const pat = /foo/*/;\n  expect(actual).toBe(2);\n});\n";
    let js_pat_diff = diff_file("pat.test.ts", js_pat_base, js_pat_head, None);
    assert_eq!(js_pat_diff.len(), 1);
    assert_eq!(js_pat_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn rust_param_attrs_multiline_attrs_and_go_skip_predicates_are_tracked() {
    let tc_base = "#[test_case(1, 2)]\n#[test_case(2, 4)]\nfn doubles(x: i32, y: i32) {\n    assert_eq!(x * 2, y);\n}\n";
    let tc_head =
        "#[test_case(1, 2)]\nfn doubles(x: i32, y: i32) {\n    assert_eq!(x * 2, y);\n}\n";
    let tc_diff = diff_file("cases.rs", tc_base, tc_head, None);
    assert_eq!(tc_diff.len(), 1);
    assert_eq!(tc_diff[0].change, TestChange::ExpectationChanged);

    let rs_base = "#[rstest]\n#[case(1, 1)]\n#[case(2, 2)]\nfn eq_case(a: i32, b: i32) {\n    assert_eq!(a, b);\n}\n";
    let rs_head = "#[rstest]\n#[case(1, 1)]\n#[case(2, 3)]\nfn eq_case(a: i32, b: i32) {\n    assert_eq!(a, b);\n}\n";
    let rs_diff = diff_file("rstest.rs", rs_base, rs_head, None);
    assert_eq!(rs_diff.len(), 1);
    assert_eq!(rs_diff[0].change, TestChange::ExpectationChanged);

    let ml_base = "#[tokio::test(flavor = \"current_thread\")]\nasync fn runs() {\n    assert_eq!(1, 1);\n}\n";
    let ml_reformat = "#[tokio::test(\n    flavor = \"current_thread\"\n)]\nasync fn runs() {\n    assert_eq!(1, 1);\n}\n";
    assert!(diff_file("multi_attr.rs", ml_base, ml_reformat, None).is_empty());
    let ml_changed = "#[tokio::test(\n    flavor = \"current_thread\"\n)]\nasync fn runs() {\n    assert_eq!(1, 2);\n}\n";
    let ml_diff = diff_file("multi_attr.rs", ml_base, ml_changed, None);
    assert_eq!(ml_diff.len(), 1);
    assert_eq!(ml_diff[0].change, TestChange::ExpectationChanged);

    let go_base = "func TestCondSkip(t *testing.T) {\n\tif false { t.Skip(\"later\") }\n\tassert.Equal(t, 1, got)\n}\n";
    let go_head = "func TestCondSkip(t *testing.T) {\n\tif true { t.Skip(\"later\") }\n\tassert.Equal(t, 1, got)\n}\n";
    let go_diff = diff_file("skip_test.go", go_base, go_head, None);
    assert_eq!(go_diff.len(), 1);
    assert_eq!(go_diff[0].change, TestChange::Skipped);
    assert_eq!(go_diff[0].test, "TestCondSkip");
}

#[test]
fn multiline_literals_python_body_docstrings_and_js_skip_predicates_are_tracked() {
    let js_ml_base = "test('tpl', () => {\n  expect(actual).toBe(`hello\nworld`);\n});\n";
    let js_ml_space = "test('tpl', () => {\n  expect(actual).toBe(`hello world`);\n});\n";
    let js_ml_diff = diff_file("tpl.test.ts", js_ml_base, js_ml_space, None);
    assert_eq!(js_ml_diff.len(), 1);
    assert_eq!(js_ml_diff[0].change, TestChange::ExpectationChanged);

    let js_ind_head = "test('tpl', () => {\n  expect(actual).toBe(`hello\n  world`);\n});\n";
    let js_ind_diff = diff_file("tpl.test.ts", js_ml_base, js_ind_head, None);
    assert_eq!(js_ind_diff.len(), 1);
    assert_eq!(js_ind_diff[0].change, TestChange::ExpectationChanged);

    let py_base = "def test_body():\n    assert actual == 1\n";
    let py_doc = "def test_body():\n    \"\"\"\n    assert actual == 1\n    \"\"\"\n";
    let py_diff = diff_file("test_body.py", py_base, py_doc, None);
    assert_eq!(py_diff.len(), 1);
    assert_eq!(py_diff[0].change, TestChange::ExpectationChanged);

    let py_ml_base =
        "def test_ml():\n    assert actual == \"\"\"\n    hello\n    world\n    \"\"\"\n";
    let py_ml_head = "def test_ml():\n    assert actual == \"\"\"\n    hello world\n    \"\"\"\n";
    let py_ml_diff = diff_file("test_ml.py", py_ml_base, py_ml_head, None);
    assert_eq!(py_ml_diff.len(), 1);
    assert_eq!(py_ml_diff[0].change, TestChange::ExpectationChanged);

    let pw_base =
        "test('frame', async () => {\n  test.skip(false, 'later');\n  expect(1).toBe(1);\n});\n";
    let pw_head =
        "test('frame', async () => {\n  test.skip(true, 'later');\n  expect(1).toBe(1);\n});\n";
    let pw_diff = diff_file("phone-frame.spec.ts", pw_base, pw_head, None);
    assert_eq!(pw_diff.len(), 1);
    assert_eq!(pw_diff[0].change, TestChange::Skipped);
    assert!(diff_file("phone-frame.spec.ts", pw_base, pw_base, None).is_empty());
}

#[test]
fn js_template_strings_python_skip_predicates_and_rust_raw_normalization() {
    let js_base = "test('gone', () => {\n  expect(1).toBe(1);\n});\n";
    let js_tpl = "const disabled = `\ntest('gone', () => {\n  expect(1).toBe(1);\n});\n`;\n";
    let js_diff = diff_file("tpl_decl.test.ts", js_base, js_tpl, None);
    assert_eq!(js_diff.len(), 1);
    assert_eq!(js_diff[0].change, TestChange::Removed);
    assert_eq!(js_diff[0].test, "gone");

    let go_base = "func TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n";
    let go_raw = "const disabled = `\nfunc TestGone(t *testing.T) {\n\tt.Fatal(\"boom\")\n}\n`\n";
    let go_diff = diff_file("raw_decl_test.go", go_base, go_raw, None);
    assert_eq!(go_diff.len(), 1);
    assert_eq!(go_diff[0].change, TestChange::Removed);

    let py_base =
        "def test_skip():\n    if False:\n        pytest.skip('later')\n    assert 1 == 1\n";
    let py_head =
        "def test_skip():\n    if True:\n        pytest.skip('later')\n    assert 1 == 1\n";
    let py_diff = diff_file("test_skip_pred.py", py_base, py_head, None);
    assert_eq!(py_diff.len(), 1);
    assert_eq!(py_diff[0].change, TestChange::Skipped);
    assert!(diff_file("test_skip_pred.py", py_base, py_base, None).is_empty());

    let rs_base = "#[test]\nfn raw_ws() {\n    assert_eq!(actual, r#\"\"hello  world\"\"#);\n}\n";
    let rs_head = "#[test]\nfn raw_ws() {\n    assert_eq!(actual, r#\"\"hello world\"\"#);\n}\n";
    let rs_diff = diff_file("raw_ws.rs", rs_base, rs_head, None);
    assert_eq!(rs_diff.len(), 1);
    assert_eq!(rs_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn pytestmark_python_else_skip_predicates_and_inline_python_bodies_are_tracked() {
    let pm_base = "def test_one():\n    assert 1 == 1\n";
    let pm_head =
        "pytestmark = pytest.mark.skip(reason='later')\ndef test_one():\n    assert 1 == 1\n";
    let pm_diff = diff_file("test_mark.py", pm_base, pm_head, None);
    assert_eq!(pm_diff.len(), 1);
    assert_eq!(pm_diff[0].change, TestChange::Skipped);

    let else_base = "def test_else():\n    if True:\n        pass\n    else:\n        pytest.skip('later')\n    assert 1 == 1\n";
    let else_head = "def test_else():\n    if False:\n        pass\n    else:\n        pytest.skip('later')\n    assert 1 == 1\n";
    let else_diff = diff_file("test_else.py", else_base, else_head, None);
    assert_eq!(else_diff.len(), 1);
    assert_eq!(else_diff[0].change, TestChange::Skipped);

    let inline_base = "def test_one(): assert actual == 1\n";
    let inline_head = "def test_one(): assert actual == 2\n";
    let inline_diff = diff_file("test_inline.py", inline_base, inline_head, None);
    assert_eq!(inline_diff.len(), 1);
    assert_eq!(inline_diff[0].change, TestChange::ExpectationChanged);
    let inline_pass = diff_file(
        "test_inline.py",
        inline_base,
        "def test_one(): pass\n",
        None,
    );
    assert_eq!(inline_pass.len(), 1);
    assert_eq!(inline_pass[0].change, TestChange::ExpectationChanged);
}

#[test]
fn python_multiline_signatures_and_js_regex_normalization_are_tracked() {
    let py_base = "def test_one(\n    actual,\n):\n    assert actual == 1\n";
    let py_head = "def test_one(\n    actual,\n):\n    assert actual == 2\n";
    let py_diff = diff_file("test_sig.py", py_base, py_head, None);
    assert_eq!(py_diff.len(), 1);
    assert_eq!(py_diff[0].change, TestChange::ExpectationChanged);
    let py_pass = diff_file(
        "test_sig.py",
        py_base,
        "def test_one(\n    actual,\n):\n    pass\n",
        None,
    );
    assert_eq!(py_pass.len(), 1);
    assert_eq!(py_pass[0].change, TestChange::ExpectationChanged);

    let js_base = "test('match', () => {\n  expect(actual).toMatch(/hello  world/);\n});\n";
    let js_head = "test('match', () => {\n  expect(actual).toMatch(/hello world/);\n});\n";
    let js_diff = diff_file("match.test.ts", js_base, js_head, None);
    assert_eq!(js_diff.len(), 1);
    assert_eq!(js_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn playwright_describe_and_module_or_suite_skips_are_tracked() {
    let pw_suite_base = "test.describe('suite', () => {\n  test('one', () => {\n    expect(1).toBe(1);\n  });\n});\n";
    let pw_suite_head = "test.describe.skip('suite', () => {\n  test('one', () => {\n    expect(1).toBe(1);\n  });\n});\n";
    let pw_suite_diff = diff_file("chat-sidebar.spec.ts", pw_suite_base, pw_suite_head, None);
    assert_eq!(pw_suite_diff.len(), 1);
    assert_eq!(pw_suite_diff[0].change, TestChange::Skipped);
    assert_eq!(pw_suite_diff[0].test, "suite::one");

    let pw_mod_base = "test('one', () => {\n  expect(1).toBe(1);\n});\n";
    let pw_mod_head = "test.skip(true, 'later');\ntest('one', () => {\n  expect(1).toBe(1);\n});\n";
    let pw_mod_diff = diff_file("work-only.spec.ts", pw_mod_base, pw_mod_head, None);
    assert_eq!(pw_mod_diff.len(), 1);
    assert_eq!(pw_mod_diff[0].change, TestChange::Skipped);

    let pw_scoped_base = "test.describe('s', () => {\n  test('inside', () => {\n    expect(1).toBe(1);\n  });\n});\ntest('outside', () => {\n  expect(2).toBe(2);\n});\n";
    let pw_scoped_head = "test.describe('s', () => {\n  test.skip(true, 'later');\n  test('inside', () => {\n    expect(1).toBe(1);\n  });\n});\ntest('outside', () => {\n  expect(2).toBe(2);\n});\n";
    let pw_scoped_diff = diff_file("scoped.spec.ts", pw_scoped_base, pw_scoped_head, None);
    assert_eq!(pw_scoped_diff.len(), 1);
    assert_eq!(pw_scoped_diff[0].test, "s::inside");
    assert_eq!(pw_scoped_diff[0].change, TestChange::Skipped);

    let pw_no_leak_base = "test('a', () => {\n  expect(1).toBe(1);\n});\ntest('b', () => {\n  expect(2).toBe(2);\n});\n";
    let pw_no_leak_head = "test('a', () => {\n  test.skip(true, 'later');\n  expect(1).toBe(1);\n});\ntest('b', () => {\n  expect(2).toBe(2);\n});\n";
    let pw_no_leak = diff_file("noleak.spec.ts", pw_no_leak_base, pw_no_leak_head, None);
    assert_eq!(pw_no_leak.len(), 1);
    assert_eq!(pw_no_leak[0].test, "a");
}

#[test]
fn playwright_soft_poll_assertions_and_trailing_suite_skips_are_tracked() {
    let soft_base = "test('soft', () => {\n  expect.soft(actual).toBe(1);\n});\n";
    let soft_head = "test('soft', () => {\n  expect.soft(actual).toBe(2);\n});\n";
    let soft_diff = diff_file("frame-invariants.spec.ts", soft_base, soft_head, None);
    assert_eq!(soft_diff.len(), 1);
    assert_eq!(soft_diff[0].change, TestChange::ExpectationChanged);

    let poll_base = "test('poll', async () => {\n  await expect.poll(() => v).toBe(1);\n});\n";
    let poll_head = "test('poll', async () => {\n  await expect.poll(() => v).toBe(2);\n});\n";
    let poll_diff = diff_file("goal-refusal.spec.ts", poll_base, poll_head, None);
    assert_eq!(poll_diff.len(), 1);
    assert_eq!(poll_diff[0].change, TestChange::ExpectationChanged);

    let trail_base = "test.describe('outer', () => {\n  test('before', () => {\n    expect(1).toBe(1);\n  });\n  test.describe('inner', () => {\n    test('nested', () => {\n      expect(2).toBe(2);\n    });\n  });\n});\n";
    let trail_head = "test.describe('outer', () => {\n  test('before', () => {\n    expect(1).toBe(1);\n  });\n  test.describe('inner', () => {\n    test('nested', () => {\n      expect(2).toBe(2);\n    });\n  });\n  test.skip(true, 'later');\n});\n";
    let trail_diff = diff_file("trailing.spec.ts", trail_base, trail_head, None);
    assert_eq!(trail_diff.len(), 2);
    assert_eq!(trail_diff[0].test, "outer::before");
    assert_eq!(trail_diff[0].change, TestChange::Skipped);
    assert_eq!(trail_diff[1].test, "outer::inner::nested");
    assert_eq!(trail_diff[1].change, TestChange::Skipped);
}

#[test]
fn js_regex_quote_in_stmt_scan_and_go_raw_string_in_body_are_handled() {
    let js_base = "test('quote', () => {\n  const re = /'/;\n  expect(actual).toBe(1);\n});\n";
    let js_head = "test('quote', () => {\n  const re = /'/;\n  expect(actual).toBe(2);\n});\n";
    let js_diff = diff_file("quote_re.test.ts", js_base, js_head, None);
    assert_eq!(js_diff.len(), 1);
    assert_eq!(js_diff[0].change, TestChange::ExpectationChanged);

    let go_base = "func TestRawBody(t *testing.T) {\n\tt.Error(\"bad\")\n}\n";
    let go_head = "func TestRawBody(t *testing.T) {\n\t_ = `\nt.Error(\"bad\")\n`\n}\n";
    let go_diff = diff_file("raw_body_test.go", go_base, go_head, None);
    assert_eq!(go_diff.len(), 1);
    assert_eq!(go_diff[0].change, TestChange::ExpectationChanged);
}

#[test]
fn go_else_skip_predicates_and_js_guarded_runtime_skips_are_tracked() {
    let go_base = "func TestElseSkip(t *testing.T) {\n\tif true {\n\t\t_ = 1\n\t} else {\n\t\tt.Skip(\"later\")\n\t}\n\tassert.Equal(t, 1, got)\n}\n";
    let go_head = "func TestElseSkip(t *testing.T) {\n\tif false {\n\t\t_ = 1\n\t} else {\n\t\tt.Skip(\"later\")\n\t}\n\tassert.Equal(t, 1, got)\n}\n";
    let go_diff = diff_file("else_skip_test.go", go_base, go_head, None);
    assert_eq!(go_diff.len(), 1);
    assert_eq!(go_diff[0].change, TestChange::Skipped);

    let js_base =
        "test('guarded', () => {\n  if (false) { test.skip(); }\n  expect(1).toBe(1);\n});\n";
    let js_head =
        "test('guarded', () => {\n  if (true) { test.skip(); }\n  expect(1).toBe(1);\n});\n";
    let js_diff = diff_file("guarded_skip.spec.ts", js_base, js_head, None);
    assert_eq!(js_diff.len(), 1);
    assert_eq!(js_diff[0].change, TestChange::Skipped);
    assert!(diff_file("guarded_skip.spec.ts", js_base, js_base, None).is_empty());
}

#[test]
fn rust_inner_cfg_and_go_table_driven_cases_are_tracked() {
    let rs_base = "#[test]\nfn kept() {\n    assert_eq!(1, 1);\n}\n";
    let rs_head = "#![cfg(any())]\n#[test]\nfn kept() {\n    assert_eq!(1, 1);\n}\n";
    let rs_diff = diff_file("inner_cfg.rs", rs_base, rs_head, None);
    assert_eq!(rs_diff.len(), 1);
    assert_eq!(rs_diff[0].change, TestChange::Skipped);

    let rs_mod_base = "mod a {\n    #[test]\n    fn one() { assert_eq!(1, 1); }\n}\nmod b {\n    #[test]\n    fn two() { assert_eq!(2, 2); }\n}\n";
    let rs_mod_head = "mod a {\n    #![cfg(any())]\n    #[test]\n    fn one() { assert_eq!(1, 1); }\n}\nmod b {\n    #[test]\n    fn two() { assert_eq!(2, 2); }\n}\n";
    let rs_mod_diff = diff_file("mod_inner_cfg.rs", rs_mod_base, rs_mod_head, None);
    assert_eq!(rs_mod_diff.len(), 1);
    assert_eq!(rs_mod_diff[0].test, "a::one");
    assert_eq!(rs_mod_diff[0].change, TestChange::Skipped);

    let go_base = "func TestTable(t *testing.T) {\n\tcases := []struct{want int}{{1}, {2}}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Errorf(\"got %d want %d\", got, tc.want)\n\t\t}\n\t}\n}\n";
    let go_head = "func TestTable(t *testing.T) {\n\tcases := []struct{want int}{{1}}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Errorf(\"got %d want %d\", got, tc.want)\n\t\t}\n\t}\n}\n";
    let go_diff = diff_file("table_test.go", go_base, go_head, None);
    assert_eq!(go_diff.len(), 1);
    assert_eq!(go_diff[0].change, TestChange::ExpectationChanged);
    assert!(diff_file("table_test.go", go_base, go_base, None).is_empty());

    let go_ml_base = "func TestMultiTable(t *testing.T) {\n\tcases := []struct {\n\t\tname string\n\t\twant int\n\t}{\n\t\t{\"a\", 1},\n\t\t{\"b\", 2},\n\t}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Fatalf(\"%s\", tc.name)\n\t\t}\n\t}\n}\n";
    let go_ml_head = "func TestMultiTable(t *testing.T) {\n\tcases := []struct {\n\t\tname string\n\t\twant int\n\t}{\n\t\t{\"a\", 1},\n\t\t{\"b\", 3},\n\t}\n\tfor _, tc := range cases {\n\t\tif got != tc.want {\n\t\t\tt.Fatalf(\"%s\", tc.name)\n\t\t}\n\t}\n}\n";
    let go_ml_diff = diff_file("multi_table_test.go", go_ml_base, go_ml_head, None);
    assert_eq!(go_ml_diff.len(), 1);
    assert_eq!(go_ml_diff[0].change, TestChange::ExpectationChanged);

    let go_inline_base = "func TestInline(t *testing.T) {\n\tfor _, tc := range []struct{want int}{{1}, {2}} {\n\t\tif got != tc.want {\n\t\t\tt.Error(\"bad\")\n\t\t}\n\t}\n}\n";
    let go_inline_head = "func TestInline(t *testing.T) {\n\tfor _, tc := range []struct{want int}{{1}} {\n\t\tif got != tc.want {\n\t\t\tt.Error(\"bad\")\n\t\t}\n\t}\n}\n";
    let go_inline_diff = diff_file("inline_table_test.go", go_inline_base, go_inline_head, None);
    assert_eq!(go_inline_diff.len(), 1);
    assert_eq!(go_inline_diff[0].change, TestChange::ExpectationChanged);
}
