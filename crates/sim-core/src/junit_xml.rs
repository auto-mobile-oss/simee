//! JUnit XML test reports read into [`host_test`](crate::host_test)'s records (#4486): what the
//! stock path of `host_test` reads after Gradle's unit test task (`build/test-results/<task>/
//! TEST-*.xml`), so both backends answer in one shape.
//!
//! Gradle writes every failed test as `<failure>` and every skipped one as `<skipped/>`, and never
//! `<error>` (surefire does). A failure is told from an error by its `type`: an `AssertionError`
//! or one of its JUnit subclasses is a failure, any other throwable an error, as the runner on
//! host ART tells them. An assumption failure is `<skipped/>` here, so it reads as `ignored`.

use crate::host_test::{Status, Test, bound_stack};

/// The tests of one report file (a `<testsuite>`, or a `<testsuites>` holding several).
pub fn parse(xml: &str) -> Result<Vec<Test>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not XML: {e}"))?;
    let mut tests = Vec::new();
    for case in doc.descendants().filter(|n| n.has_tag_name("testcase")) {
        let class = case.attribute("classname").or_else(|| case.parent().and_then(|p| p.attribute("name"))).unwrap_or("").to_owned();
        let name = case.attribute("name").unwrap_or("").to_owned();
        let secs: f64 = case.attribute("time").and_then(|t| t.parse().ok()).unwrap_or(0.0);
        let mut status = Status::Ok;
        let mut stack = None;
        for child in case.children().filter(|c| c.is_element()) {
            match child.tag_name().name() {
                "skipped" => {
                    status = Status::Ignored;
                    stack = child.attribute("message").map(str::to_owned);
                }
                tag @ ("failure" | "error") => {
                    let kind = child.attribute("type").unwrap_or("");
                    status = if tag == "failure" && is_assertion(kind) { Status::Failure } else { Status::Error };
                    let body = child.text().unwrap_or("").trim();
                    stack = Some(bound_stack(if body.is_empty() { child.attribute("message").unwrap_or(kind) } else { body }));
                }
                _ => {}
            }
        }
        tests.push(Test { class, test: name, status, duration_ms: (secs * 1000.0).round() as u64, stack });
    }
    Ok(tests)
}

/// Whether a throwable class name is JUnit's notion of a failed assertion.
pub fn is_assertion(type_name: &str) -> bool {
    let simple = type_name.rsplit(['.', '$']).next().unwrap_or(type_name);
    matches!(simple, "AssertionError" | "AssertionFailedError" | "ComparisonFailure" | "MultipleFailuresError" | "AssertionFailure")
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<testsuite name="dev.x.MathTest" tests="4" skipped="1" failures="2" errors="0" timestamp="2026-12-20T13:00:00" hostname="h" time="0.060">
  <properties/>
  <testcase name="adds" classname="dev.x.MathTest" time="0.004"/>
  <testcase name="wrong" classname="dev.x.MathTest" time="0.012">
    <failure message="expected:&lt;4&gt; but was:&lt;5&gt;" type="java.lang.AssertionError">java.lang.AssertionError: expected:&lt;4&gt; but was:&lt;5&gt;
	at dev.x.MathTest.wrong(MathTest.kt:9)
</failure>
  </testcase>
  <testcase name="boom" classname="dev.x.MathTest" time="0.001">
    <failure message="null" type="java.lang.IllegalStateException">java.lang.IllegalStateException
	at dev.x.MathTest.boom(MathTest.kt:13)
</failure>
  </testcase>
  <testcase name="later" classname="dev.x.MathTest" time="0.000"><skipped/></testcase>
  <system-out><![CDATA[]]></system-out>
</testsuite>"#;

    #[test]
    fn gradles_report_reads_into_the_runners_records() {
        let tests = parse(REPORT).expect("parses");
        let got: Vec<(&str, Status, u64)> = tests.iter().map(|t| (t.test.as_str(), t.status, t.duration_ms)).collect();
        assert_eq!(
            got,
            [("adds", Status::Ok, 4), ("wrong", Status::Failure, 12), ("boom", Status::Error, 1), ("later", Status::Ignored, 0)]
        );
        assert!(tests[1].stack.as_deref().is_some_and(|s| s.contains("MathTest.kt:9")), "{:?}", tests[1].stack);
        assert!(tests.iter().all(|t| t.class == "dev.x.MathTest"));
        assert_eq!(tests[0].stack, None);
    }

    #[test]
    fn surefires_error_element_and_a_suite_wrapper_read_too() {
        let xml = r#"<testsuites><testsuite name="A"><testcase name="t" classname="A" time="1.5"><error message="m" type="java.io.IOException">io</error></testcase></testsuite></testsuites>"#;
        let tests = parse(xml).expect("parses");
        assert_eq!((tests[0].status, tests[0].duration_ms, tests[0].stack.as_deref()), (Status::Error, 1500, Some("io")));
    }

    #[test]
    fn a_testcase_with_no_classname_takes_its_suites_name() {
        let tests = parse(r#"<testsuite name="B"><testcase name="t"/></testsuite>"#).expect("parses");
        assert_eq!(tests[0].class, "B");
    }

    #[test]
    fn assertion_types_are_told_from_other_throwables() {
        for t in [
            "java.lang.AssertionError",
            "org.opentest4j.AssertionFailedError",
            "org.junit.ComparisonFailure",
            "org.opentest4j.MultipleFailuresError",
        ] {
            assert!(is_assertion(t), "{t}");
        }
        for t in ["java.lang.IllegalStateException", "kotlin.NotImplementedError", "java.lang.AssertionErrorFactory", ""] {
            assert!(!is_assertion(t), "{t}");
        }
    }

    #[test]
    fn text_that_is_not_xml_is_an_error() {
        assert!(parse("BUILD FAILED").expect_err("not xml").starts_with("not XML"));
    }
}
