//! Tests the printer ([`crate::print`]) against every query that the project has: each case of the
//! corpus, and each example in the documentation.
//!
//! For each query that parses, printing its syntax tree must give code that
//!
//! - is on one line,
//! - parses back to the same tree,
//! - prints as itself (so printing is idempotent), and
//! - compiles to exactly what the query compiles to: the same SQL and annotations, or the same
//!   error.
//!
//! The printer's own tests (in the parser crate) cover each construct, and its edge cases. This is
//! here because the corpus is, and because only the compiler can say that two queries mean the
//! same.

use std::panic::{catch_unwind, AssertUnwindSafe};

use super::corpus_loader::{
    build_case_options, build_options, has_soloed, is_skipped, is_soloed, load_cases,
};
use super::docs_examples::{load_examples, Expectation, DIALECTS};
use super::get_test_resource;
use crate::ast::Query;
use crate::options::{IdentifierResolution, Options};
use crate::{parse, print, CompileResult, Compiler, Error};

/// A query's syntax tree, and the tree that its printed form parses to. The two are equal.
struct RoundTrip {
    printed: String,
    original: Query,
    reparsed: Query,
}

/// Checks that the printed form of `source` parses back to the tree that `source` parses to.
/// `None` if `source` doesn't parse.
fn round_trip(source: &str) -> Option<Result<RoundTrip, String>> {
    let original = parse(source).ok()?;
    let printed = print::query(&original);
    let problem = |problem: &str| Err(format!("{problem}\n\nPrinted:\n{printed}"));
    if printed.contains('\n') {
        return Some(problem("The printed query has a line break in it."));
    }
    let reparsed = match parse(&printed) {
        Ok(reparsed) => reparsed,
        Err(error) => {
            let rendered = error.render(&printed);
            return Some(problem(&format!(
                "The printed query doesn't parse:\n{rendered}"
            )));
        }
    };
    if reparsed != original {
        return Some(problem(&format!(
            "The printed query parses to a different tree.\n\nOriginal:\n{original:?}\n\n\
             Reparsed:\n{reparsed:?}"
        )));
    }
    let reprinted = print::query(&reparsed);
    if reprinted != printed {
        return Some(problem(&format!(
            "The printed query prints differently:\n{reprinted}"
        )));
    }
    Some(Ok(RoundTrip {
        printed,
        original,
        reparsed,
    }))
}

/// What matters of the outcome of compiling a query, for comparing two queries that are written
/// differently: everything but the locations in an error, which are relative to the source.
fn outcome(result: Result<CompileResult, Error>) -> Result<String, String> {
    match result {
        Ok(result) => Ok(serde_json::to_string_pretty(&result).unwrap()),
        Err(error) => Err(format!(
            "{:?}: {}\nhint: {:?}",
            error.kind, error.message, error.hint
        )),
    }
}

/// Checks that a query and its printed form compile to the same thing. (Compiling a tree is what
/// compiling the code that it was parsed from does, once it has parsed it.)
fn same_outcome(compiler: &Compiler, round_trip: &RoundTrip) -> Result<(), String> {
    let compile = |tree: &Query| {
        // A compiler panic is a failure of this query, not of the whole test.
        catch_unwind(AssertUnwindSafe(|| compiler.compile_query(tree.clone())))
            .map(outcome)
            .map_err(|_| "The compiler panicked.".to_string())
    };
    let original = compile(&round_trip.original)?;
    let reprinted = compile(&round_trip.reparsed)?;
    if original == reprinted {
        return Ok(());
    }
    let show = |outcome: Result<String, String>| outcome.unwrap_or_else(|error| error);
    Err(format!(
        "The printed query compiles differently.\n\nPrinted:\n{}\n\nOriginal \
         outcome:\n{}\n\nPrinted outcome:\n{}",
        round_trip.printed,
        show(original),
        show(reprinted)
    ))
}

fn report(location: &str, source: &str, problem: &str) -> String {
    format!("\n── {location} ──\n{source}\n\n{problem}\n")
}

#[test]
fn corpus_queries_round_trip_through_the_printer() {
    let cases = load_cases();
    // As in the corpus test itself, soloing some cases leaves the others out.
    let soloed = has_soloed(&cases);
    let mut checked = 0usize;
    let mut failures = 0usize;
    for case in &cases {
        if is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let location = format!("corpus.md:{} {}", case.line_number, case.name);
        // Every case of the corpus compiles, so it parses.
        let round_trip = match round_trip(source).expect("a corpus query should parse") {
            Ok(round_trip) => round_trip,
            Err(problem) => {
                println!("{}", report(&location, source, &problem));
                failures += 1;
                continue;
            }
        };
        let options = build_case_options(&case.options, &case.options.dialect);
        let compiler = Compiler::new(&case.options.schema_json, options).unwrap();
        if let Err(problem) = same_outcome(&compiler, &round_trip) {
            println!("{}", report(&location, source, &problem));
            failures += 1;
        }
        checked += 1;
    }
    // Guards against the corpus moving without this test following it.
    assert!(
        soloed || checked > 500,
        "expected to check the corpus, but checked only {checked} cases"
    );
    assert_eq!(
        failures, 0,
        "{failures} of {checked} corpus queries failed. See output above."
    );
    println!("{checked} corpus queries round-trip through the printer.");
}

#[test]
fn docs_examples_round_trip_through_the_printer() {
    let examples = load_examples();
    let schema_json = get_test_resource("issue_schema.json");
    let mut checked = 0usize;
    let mut unparsed = 0usize;
    let mut failures = 0usize;
    for example in &examples {
        let location = example.location();
        let round_trip = match round_trip(&example.source) {
            Some(Ok(round_trip)) => round_trip,
            Some(Err(problem)) => {
                println!("{}", report(&location, &example.source, &problem));
                failures += 1;
                continue;
            }
            // Only an example of a syntax error can fail to parse.
            None => {
                assert_eq!(
                    example.expectation,
                    Expectation::Fails,
                    "{location}: the example doesn't parse"
                );
                unparsed += 1;
                continue;
            }
        };
        for dialect in DIALECTS {
            let options = Options {
                limit: example.limit,
                offset: example.offset,
                ..build_options(IdentifierResolution::Flexible, dialect)
            };
            let compiler = Compiler::new(&schema_json, options).unwrap();
            if let Err(problem) = same_outcome(&compiler, &round_trip) {
                println!(
                    "{}",
                    report(
                        &format!("{location} ({dialect})"),
                        &example.source,
                        &problem
                    )
                );
                failures += 1;
            }
        }
        checked += 1;
    }
    assert!(
        checked > 100,
        "expected to check the docs' examples, but checked only {checked}"
    );
    assert_eq!(
        failures, 0,
        "{failures} failure(s) among {checked} examples. See output above."
    );
    println!(
        "{checked} documentation examples round-trip through the printer ({unparsed} more are \
         examples of syntax errors, which don't parse)."
    );
}
