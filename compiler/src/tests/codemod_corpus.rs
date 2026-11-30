//! Tests the analysis and the renaming of code ([`crate::analysis`], [`crate::codemod`]) on every
//! query that the project has: the corpus, and the documentation's examples. See [`check_query`]
//! for what must hold of each.

use std::panic::{catch_unwind, AssertUnwindSafe};

use super::corpus_loader::{
    build_case_options, build_options, has_soloed, is_skipped, is_soloed, load_cases,
};
use super::docs_examples::load_examples;
use super::get_test_resource;
use crate::analysis::{analyze, AnalysisRequest, Column, Dependency};
use crate::ast::{ColumnSpec, ResultColumnStatement, TableName};
use crate::codemod::workspace::Workspace;
use crate::compiler::is_builtin_scalar_function;
use crate::compiler::trace::OutputColumn;
use crate::options::{IdentifierResolution, Options};
use crate::schema::edit::SchemaEdit;
use crate::{
    parse_display, print, AnnotationValue, Code, CompileResult, Compiler, Error, ErrorKind,
    ModOutcome, Modification, Target,
};

/// A name that no query uses, which needs no backticks.
const PLAIN_NAME: &str = "zq_fresh_name";

/// A name that no query uses, which has to be written within backticks.
const QUOTED_NAME: &str = "Zq fresh-name 2";

/// `target`, as it's named once `renamed` has the new name `name`.
fn after_rename(target: &Target, renamed: &Target, name: &str) -> Target {
    let mut target = target.clone();
    match renamed {
        // Everything in the schema, or in a schema within it, follows.
        Target::Schema { schema: path } => match &mut target {
            Target::Schema { schema }
            | Target::Table { schema, .. }
            | Target::Column { schema, .. }
            | Target::ComputedColumn { schema, .. }
            | Target::CustomComparison { schema, .. } => {
                if schema.starts_with(path) {
                    schema[path.len() - 1] = name.to_owned();
                }
            }
            _ => {}
        },
        // So does everything of the table.
        Target::Table {
            schema: of_schema,
            table: of_table,
        } => match &mut target {
            Target::Table { schema, table }
            | Target::Column { schema, table, .. }
            | Target::ComputedColumn { schema, table, .. }
            | Target::CustomComparison { schema, table, .. } => {
                if schema == of_schema && table == of_table {
                    *table = name.to_owned();
                }
            }
            _ => {}
        },
        _ => {
            if target == *renamed {
                match &mut target {
                    Target::Column { column: old, .. }
                    | Target::Constant { name: old }
                    | Target::Function { name: old }
                    | Target::ComputedColumn { name: old, .. }
                    | Target::CustomComparison { name: old, .. }
                    | Target::TableDefinition { name: old } => *old = name.to_owned(),
                    _ => {}
                }
            }
        }
    }
    target
}

/// The name that `target` has: the last name of a schema, or the name of anything else.
fn name_of(target: &Target) -> &str {
    match target {
        Target::Schema { schema } => schema.last().unwrap(),
        Target::Table { table, .. } => table,
        Target::Column { column, .. } => column,
        Target::Constant { name }
        | Target::Function { name }
        | Target::ComputedColumn { name, .. }
        | Target::CustomComparison { name, .. }
        | Target::TableDefinition { name } => name,
    }
}

/// The change that renaming `target` to `name` is to the database, if it's one.
fn schema_edit<'a>(target: &'a Target, name: &'a str) -> Option<SchemaEdit<'a>> {
    match target {
        Target::Schema { schema } => Some(SchemaEdit::RenameSchema { schema, name }),
        Target::Table { schema, table } => Some(SchemaEdit::RenameTable {
            schema,
            table,
            name,
        }),
        Target::Column {
            schema,
            table,
            column,
        } => Some(SchemaEdit::RenameColumn {
            schema,
            table,
            column,
            name,
        }),
        _ => None,
    }
}

fn json<T: serde::Serialize>(value: &T) -> Result<String, String> {
    serde_json::to_string(value).map_err(|error| format!("It doesn't serialize: {error}"))
}

/// The dependencies, each as JSON, sorted.
fn dependency_set(dependencies: &[Dependency]) -> Result<Vec<String>, String> {
    let mut set = dependencies
        .iter()
        .map(json)
        .collect::<Result<Vec<_>, _>>()?;
    set.sort();
    Ok(set)
}

/// What a rename mustn't change of a column of the result: all but its expression, with the
/// lineage named as it is after the rename.
fn column_facts(column: &Column, rename: Option<(&Target, &str)>) -> Result<String, String> {
    let mut lineage = column.lineage.clone();
    if let (Some(lineage), Some((renamed, name))) = (&mut lineage, rename) {
        let origin = Target::Column {
            schema: lineage.schema.clone(),
            table: lineage.table.clone(),
            column: lineage.column.clone(),
        };
        let Target::Column {
            schema,
            table,
            column,
        } = after_rename(&origin, renamed, name)
        else {
            unreachable!()
        };
        (lineage.schema, lineage.table, lineage.column) = (schema, table, column);
    }
    let lineage = json(&lineage)?;
    Ok(format!(
        "{} {} {lineage}",
        json(&column.r#type)?,
        json(&column.alias)?
    ))
}

/// What's the same of two pieces of SQL whose names may be spelled differently, as flexible
/// identifier resolution lets them be: its letters and digits, without regard to case.
fn spelled_alike(sql: &str) -> String {
    sql.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Parses and traces the query `source`, as analyzing or modifying it begins by doing.
fn open<'a>(compiler: &'a Compiler, source: &'a str) -> Result<Workspace<'a>, String> {
    catch_unwind(AssertUnwindSafe(|| {
        Workspace::open(compiler, "", Code::Query(source))
    }))
    .map_err(|_| "Tracing the query panicked.".to_string())?
    .map_err(|error| format!("The query isn't analyzed:\n{}", error.render(source)))
}

/// Makes `modification` to the code of `workspace`, as [`Compiler::modify`] does. A modification
/// that can't be made is the inner error.
fn modify(
    workspace: &Workspace,
    modification: &Modification,
) -> Result<Result<ModOutcome, Error>, String> {
    catch_unwind(AssertUnwindSafe(|| {
        workspace
            .apply(modification)
            .and_then(|applied| applied.outcome())
    }))
    .map_err(|_| format!("{modification:?} panicked."))
}

/// Why a modification that should have been made wasn't.
fn refusal(source: &str, modification: &Modification, error: &Error) -> String {
    format!("{modification:?} fails:\n{}", error.render(source))
}

/// Whether `target` is a definition that takes the place of something that isn't a definition:
/// a column of its table, a table of the database, a built-in function, or what the compiler
/// does when a comparison isn't configured (a custom comparison that the compiler looks for by
/// name).
///
/// Such a definition can't always be renamed, since code may depend on it without naming it: a
/// glob lists a computed column in place of the column of its name, and a search term is
/// searched for as `__querydown_default_text_search` says. And it can never be renamed *to* that
/// name, which is taken by what it would take the place of.
fn takes_a_place(compiler: &Compiler, target: &Target) -> bool {
    let options = compiler.options();
    let schema = compiler.schema();
    match target {
        Target::ComputedColumn {
            schema: names,
            table,
            name,
        }
        | Target::CustomComparison {
            schema: names,
            table,
            name,
        } => {
            let table = TableName::in_schema(names.clone(), table.as_str());
            let column = schema
                .find_table(options, &table)
                .and_then(|table| schema.find_column(options, table, name));
            name.starts_with("__querydown_") || column.is_some()
        }
        Target::TableDefinition { name } => schema
            .find_table(options, &TableName::new(name.as_str()))
            .is_some(),
        Target::Function { name } => is_builtin_scalar_function(name),
        _ => false,
    }
}

fn compile(compiler: &Compiler, source: &str) -> Result<CompileResult, String> {
    compiler
        .compile(source.to_string())
        .map_err(|error| format!("It doesn't compile:\n{}", error.render(source)))
}

/// What was checked.
#[derive(Default)]
struct Tally {
    queries: usize,
    renames: usize,
    /// The renames that changed the code.
    modified: usize,
    /// The renames that were checked by renaming back.
    restored: usize,
    /// The renames that were refused, of a definition that takes the place of something.
    refused: usize,
}

/// Checks that the expression of each of `columns` is code that parses, as a result column, to
/// the expression that the compiler traced, and that the printer prints the same way again.
fn check_expressions(columns: &[Column], traced: &[OutputColumn]) -> Result<(), String> {
    let check = |expression: &str, spec: &ColumnSpec, traced: &OutputColumn| {
        if spec.expr != traced.expr {
            return Err(format!(
                "The expression `{expression}` parses to another expression than the column's."
            ));
        }
        if print::expr(&spec.expr) != *expression {
            return Err(format!(
                "The expression `{expression}` is printed another way once parsed."
            ));
        }
        Ok(())
    };
    let parse_one = |expression: &str| -> Result<ColumnSpec, String> {
        let statements = parse_display(&format!("${expression}"))
            .map_err(|error| format!("The expression `{expression}` doesn't parse: {error}"))?;
        match <[ResultColumnStatement; 1]>::try_from(statements) {
            Ok([ResultColumnStatement::Spec(spec)]) => Ok(spec),
            _ => Err(format!("The expression `{expression}` isn't one column.")),
        }
    };
    // All at once, which is quicker. If that doesn't work out, one by one, to find the one.
    let together: Vec<String> = columns
        .iter()
        .map(|column| format!("${}", column.expression))
        .collect();
    let all_good = parse_display(&together.join("\n")).is_ok_and(|statements| {
        statements.len() == columns.len()
            && statements.iter().zip(columns.iter().zip(traced)).all(
                |(statement, (column, traced))| match statement {
                    ResultColumnStatement::Spec(spec) => {
                        check(&column.expression, spec, traced).is_ok()
                    }
                    ResultColumnStatement::Glob(_) => false,
                },
            )
    });
    if all_good {
        return Ok(());
    }
    for (column, traced) in columns.iter().zip(traced) {
        check(&column.expression, &parse_one(&column.expression)?, traced)?;
    }
    Err("The expressions parse one by one, but not one after another.".to_string())
}

/// How much of a set of queries to check.
#[derive(Clone, Copy)]
struct Sampling {
    /// Which query this is, to vary what's sampled from one query to the next.
    number: usize,
    /// Of the query's dependencies, one in this many is renamed.
    rename_one_in: usize,
}

/// Checks the analysis and the renaming of the query `source`, with a compiler made of
/// `schema_json` and the options that `options` builds.
///
/// If the query compiles:
///
/// - Its analysis succeeds, serializes to JSON, and describes a column for each column of the
///   compiled query's result.
/// - The expression of each column is code that parses, as a result column, to the expression
///   that the compiler traced, and that the printer prints the same way again.
/// - **Each of its dependencies can be renamed** (or one in so many, as `sampling` says), to a
///   name that's used nowhere. (Every other name needs backticks.) The renamed code compiles
///   against the database with the same thing renamed. It depends on exactly what the original
///   did, each under the name it has after the rename, and its columns have the types, aliases,
///   and lineages that they had.
/// - For one rename in three, **renaming it back** — in the renamed code, against the renamed
///   database — gives code that compiles to **the SQL that the original compiles to**, with
///   the same annotations. The SQL is identical under strict identifier resolution, and
///   identical but for how its names are spelled under flexible resolution (where the original
///   may spell a name its own way: `Title` for `title`).
///
/// The exception is a definition that takes the place of something (see [`takes_a_place`]),
/// whose renaming may be refused, with a modification error.
///
/// If the query doesn't compile, analyzing it fails with the same error.
///
/// Parsing is most of what this costs (in a debug build, a parse takes twenty times as long as
/// compiling what was parsed), so the code is parsed once for all of its renames: this calls
/// what [`Compiler::analyze`] and [`Compiler::modify`] call once they've parsed and traced the
/// code. For one query in five, it calls them too, and they have to agree.
fn check_query(
    schema_json: &str,
    options: &dyn Fn() -> Options,
    source: &str,
    sampling: Sampling,
    tally: &mut Tally,
) -> Result<(), String> {
    let Sampling {
        number,
        rename_one_in,
    } = sampling;
    let compiler = Compiler::new(schema_json, options()).unwrap();
    let request = AnalysisRequest::new().with_dependencies().with_columns();
    let original = match compiler.compile(source.to_string()) {
        Ok(original) => original,
        Err(error) => {
            return match compiler.analyze("", Code::Query(source), &request) {
                Err(analysis_error) if analysis_error == error => Ok(()),
                Err(_) => Err("Analyzing fails with another error than compiling.".to_string()),
                Ok(_) => Err("The query doesn't compile, but is analyzed.".to_string()),
            };
        }
    };
    tally.queries += 1;
    let workspace = open(&compiler, source)?;
    let analysis = analyze(&workspace, &request);
    json(&analysis)?;
    let through_the_api = number % 5 == 0;
    if through_the_api
        && compiler.analyze("", Code::Query(source), &request) != Ok(analysis.clone())
    {
        return Err("`Compiler::analyze` gives another analysis.".to_string());
    }
    let dependencies = analysis.dependencies.as_ref().unwrap();
    let columns = analysis.columns.as_ref().unwrap();

    if columns.len() != original.column_annotations.len() {
        return Err(format!(
            "The analysis has {} columns, but the result has {}.",
            columns.len(),
            original.column_annotations.len()
        ));
    }
    check_expressions(columns, &workspace.trace.columns)?;

    for (index, dependency) in dependencies.iter().enumerate() {
        if (index + number) % rename_one_in != 0 {
            continue;
        }
        let target = &dependency.target;
        let quotable = !matches!(target, Target::Constant { .. } | Target::Function { .. });
        let name = match quotable && index % 2 == 1 {
            true => QUOTED_NAME,
            false => PLAIN_NAME,
        };
        let problem = |problem: String| format!("Renaming {target:?} to `{name}`: {problem}");
        tally.renames += 1;
        let may_be_refused = takes_a_place(&compiler, target);
        let rename = Modification::rename(target.clone(), name);
        let made = modify(&workspace, &rename).map_err(&problem)?;
        if through_the_api
            && index == 0
            && compiler.modify("", Code::Query(source), &rename) != made
        {
            return Err(problem("`Compiler::modify` does otherwise.".to_string()));
        }
        let outcome = match made {
            Ok(outcome) => outcome,
            Err(error) if may_be_refused && error.kind == ErrorKind::Modification => {
                tally.refused += 1;
                continue;
            }
            Err(error) => return Err(problem(refusal(source, &rename, &error))),
        };
        let renamed_code = outcome.code().unwrap_or(source);
        if outcome.is_modified() {
            tally.modified += 1;
        }

        let edited;
        let renamed_compiler = match schema_edit(target, name) {
            Some(edit) => {
                edited = compiler.with_edited_schema(edit, options()).unwrap();
                &edited
            }
            None => &compiler,
        };
        let located = |problem: String| format!("{problem}\nThe renamed code:\n{renamed_code}");
        // The renamed code compiles, since it's traced.
        let renamed = open(renamed_compiler, renamed_code)
            .map_err(&located)
            .map_err(&problem)?;
        let renamed_analysis = analyze(&renamed, &request);

        let expected: Vec<Dependency> = dependencies
            .iter()
            .map(|dependency| {
                let mut dependency = dependency.clone();
                dependency.target = after_rename(&dependency.target, target, name);
                dependency
            })
            .collect();
        let found = renamed_analysis.dependencies.as_ref().unwrap();
        if dependency_set(found)? != dependency_set(&expected)? {
            return Err(problem(located(format!(
                "The renamed code depends on other things.\n  Expected: {:?}\n  Found:    {:?}",
                dependency_set(&expected)?,
                dependency_set(found)?
            ))));
        }
        let renamed_columns = renamed_analysis.columns.as_ref().unwrap();
        if renamed_columns.len() != columns.len() {
            return Err(problem(located(
                "The columns differ in number.".to_string(),
            )));
        }
        for (before, after) in columns.iter().zip(renamed_columns) {
            let (before, after) = (
                column_facts(before, Some((target, name)))?,
                column_facts(after, None)?,
            );
            if before != after {
                return Err(problem(located(format!(
                    "A column changed.\n  Before: {before}\n  After:  {after}"
                ))));
            }
        }

        // And back again, for a sample.
        if (index / rename_one_in + number) % 3 != 0 {
            continue;
        }
        let renamed_target = after_rename(target, target, name);
        let back = Modification::rename(renamed_target, name_of(target));
        let restored = match modify(&renamed, &back).map_err(&problem)? {
            Ok(outcome) => outcome,
            // Its name is taken by what it took the place of.
            Err(error) if may_be_refused && error.kind == ErrorKind::Modification => {
                tally.refused += 1;
                continue;
            }
            Err(error) => {
                return Err(problem(located(refusal(renamed_code, &back, &error))));
            }
        };
        tally.restored += 1;
        if restored.is_modified() != outcome.is_modified() {
            return Err(problem(located(
                "Renaming it back changes the code only one way.".to_string(),
            )));
        }
        let restored_code = restored.code().unwrap_or(renamed_code);
        let restored = compile(&compiler, restored_code)
            .map_err(|problem| format!("{problem}\nThe restored code:\n{restored_code}"))
            .map_err(&problem)?;
        let strict = options().identifier_resolution == IdentifierResolution::Strict;
        let same_sql = match strict {
            true => restored.sql == original.sql,
            false => spelled_alike(&restored.sql) == spelled_alike(&original.sql),
        };
        if !same_sql {
            return Err(problem(format!(
                "Renamed back, the code compiles to other SQL.\nThe restored code:\n\
                 {restored_code}\n  Original SQL: {}\n  Restored SQL: {}",
                original.sql, restored.sql
            )));
        }
        if restored.column_annotations != original.column_annotations
            || restored.query_annotation != original.query_annotation
        {
            return Err(problem("Renamed back, the annotations differ.".to_string()));
        }
    }
    Ok(())
}

fn report(location: &str, source: &str, problem: &str) -> String {
    format!("\n── {location} ──\n{source}\n\n{problem}\n")
}

fn summary(tally: &Tally) -> String {
    format!(
        "{} queries, {} renames: {} changed the code, {} were checked by renaming back, {} were \
         refused",
        tally.queries, tally.renames, tally.modified, tally.restored, tally.refused
    )
}

/// Checks every other query of the corpus: those whose number is `parity`, modulo two. (The
/// corpus is checked in two halves so that they run at the same time.)
fn check_corpus(parity: usize) {
    let cases = load_cases();
    // As in the corpus test itself, soloing some cases leaves the others out.
    let soloed = has_soloed(&cases);
    let mut tally = Tally::default();
    let mut failures = 0usize;
    for (number, case) in cases.iter().enumerate() {
        if number % 2 != parity || is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let options = || build_case_options(&case.options, &case.options.dialect);
        let sampling = Sampling {
            // The halves take turns, so that what's sampled still varies.
            number: number / 2,
            rename_one_in: 1,
        };
        let checked = check_query(
            &case.options.schema_json,
            &options,
            source,
            sampling,
            &mut tally,
        );
        if let Err(problem) = checked {
            let location = format!("corpus.md:{} {}", case.line_number, case.name);
            println!("{}", report(&location, source, &problem));
            failures += 1;
        }
    }
    println!("{}", summary(&tally));
    // Guards against the corpus moving without this test following it, and against a change
    // that has every rename refused.
    assert!(
        soloed
            || (tally.queries > 250
                && tally.modified > 1000
                && tally.restored > 400
                && tally.refused < 50),
        "expected to check the corpus, but checked only: {}",
        summary(&tally)
    );
    assert_eq!(
        failures, 0,
        "{failures} corpus queries failed. See output above."
    );
}

#[test]
fn every_corpus_query_is_analyzed_and_renamed_first_half() {
    check_corpus(0);
}

#[test]
fn every_corpus_query_is_analyzed_and_renamed_second_half() {
    check_corpus(1);
}

#[test]
fn every_docs_example_is_analyzed_and_renamed() {
    let examples = load_examples();
    let schema_json = get_test_resource("issue_schema.json");
    let mut tally = Tally::default();
    let mut failures = 0usize;
    for (number, example) in examples.iter().enumerate() {
        // What a query refers to doesn't depend on the dialect of the SQL.
        let options = || Options {
            limit: example.limit,
            offset: example.offset,
            ..build_options(IdentifierResolution::Flexible, "postgres")
        };
        // The examples show what the corpus tests, so a sample of their renames will do.
        let sampling = Sampling {
            number,
            rename_one_in: 2,
        };
        let checked = check_query(
            &schema_json,
            &options,
            &example.source,
            sampling,
            &mut tally,
        );
        if let Err(problem) = checked {
            println!("{}", report(&example.location(), &example.source, &problem));
            failures += 1;
        }
    }
    println!("{}", summary(&tally));
    assert!(
        tally.queries > 200 && tally.modified > 400 && tally.restored > 150 && tally.refused < 50,
        "expected to check the docs' examples, but checked only: {}",
        summary(&tally)
    );
    assert_eq!(failures, 0, "{failures} failure(s). See output above.");
}

// -------------------------------------------------------------------------------------------------
// Queries whose definitions are a prelude
// -------------------------------------------------------------------------------------------------

/// What was checked of the queries that were split into a prelude and code.
#[derive(Default)]
struct SplitTally {
    queries: usize,
    renames: usize,
    /// The renames that changed the prelude, and those that changed the code.
    prelude_modified: usize,
    code_modified: usize,
    /// The renames that the code refused because its prelude couldn't follow.
    not_followed: usize,
}

/// Splits the query `source` where its definitions end, into a prelude (the definitions) and
/// code (the rest), and checks that renaming commutes with the split: for one in two of the
/// query's dependencies, renaming it in the prelude (as definitions, on their own) and in the
/// code (with the prelude) gives the two parts of what renaming it in the whole query gives,
/// byte for byte.
///
/// The exception is a rename that the prelude can't follow on its own (a column that's named in
/// a function or a constant of the prelude, which reads it from whatever table it's used on):
/// then the code that uses the definition refuses the rename, with an error located in the
/// prelude.
///
/// Also, the code depends on nothing that the whole query doesn't.
fn check_split_query(
    schema_json: &str,
    options: &dyn Fn() -> Options,
    source: &str,
    number: usize,
    tally: &mut SplitTally,
) -> Result<(), String> {
    let compiler = Compiler::new(schema_json, options()).unwrap();
    let Ok(query) = crate::parse(source) else {
        return Ok(());
    };
    let split = query.base_table_loc.span().unwrap().start.offset;
    let (prelude, code) = source.split_at(split);
    if prelude.trim().is_empty() || compiler.compile_query(query).is_err() {
        return Ok(());
    }
    tally.queries += 1;
    let request = AnalysisRequest::new().with_dependencies();
    let whole = open(&compiler, source)?;
    let dependencies = analyze(&whole, &request).dependencies.unwrap();

    let definitions = Workspace::open(&compiler, "", Code::Definitions(prelude))
        .map_err(|error| format!("The prelude isn't analyzed:\n{}", error.render(prelude)))?;
    let with_prelude = Workspace::open(&compiler, prelude, Code::Query(code))
        .map_err(|error| format!("The code isn't analyzed: {error}"))?;
    let targets: Vec<&Target> = dependencies.iter().map(|d| &d.target).collect();
    for dependency in analyze(&with_prelude, &request).dependencies.unwrap() {
        if !targets.contains(&&dependency.target) {
            return Err(format!(
                "The code depends on {:?}, which the whole query doesn't.",
                dependency.target
            ));
        }
    }

    for (index, target) in targets.iter().enumerate() {
        if !(index + number).is_multiple_of(2) {
            continue;
        }
        let problem = |problem: String| format!("Renaming {target:?}: {problem}");
        let rename = Modification::rename((*target).clone(), PLAIN_NAME);
        // What a definition that takes the place of something is renamed to isn't the point
        // here.
        let Ok(expected) = modify(&whole, &rename).map_err(&problem)? else {
            continue;
        };
        tally.renames += 1;
        let expected = expected.code().unwrap_or(source);
        let renamed_prelude = modify(&definitions, &rename).map_err(&problem)?;
        let renamed_code = modify(&with_prelude, &rename).map_err(&problem)?;
        match (renamed_prelude, renamed_code) {
            (Ok(renamed_prelude), Ok(renamed_code)) => {
                tally.prelude_modified += usize::from(renamed_prelude.is_modified());
                tally.code_modified += usize::from(renamed_code.is_modified());
                let found = format!(
                    "{}{}",
                    renamed_prelude.code().unwrap_or(prelude),
                    renamed_code.code().unwrap_or(code)
                );
                if found != expected {
                    return Err(problem(format!(
                        "The prelude and the code are renamed otherwise than the whole query.\n\
                         Whole:\n{expected}\nIn parts:\n{found}"
                    )));
                }
            }
            (Ok(_), Err(error))
                if error.kind == ErrorKind::Modification
                    && error.section == Some(crate::Section::Prelude) =>
            {
                tally.not_followed += 1;
            }
            (Ok(_), Err(error)) => {
                return Err(problem(format!(
                    "The code refuses the rename: {error} (in {:?})",
                    error.section
                )));
            }
            (Err(error), _) => {
                return Err(problem(format!(
                    "The prelude refuses the rename:\n{}",
                    error.render(prelude)
                )));
            }
        }
    }
    Ok(())
}

#[test]
fn renaming_commutes_with_splitting_a_query_into_a_prelude_and_code() {
    let cases = load_cases();
    let soloed = has_soloed(&cases);
    let mut tally = SplitTally::default();
    let mut failures = 0usize;
    for (number, case) in cases.iter().enumerate() {
        if is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let options = || build_case_options(&case.options, &case.options.dialect);
        let checked = check_split_query(
            &case.options.schema_json,
            &options,
            source,
            number,
            &mut tally,
        );
        if let Err(problem) = checked {
            let location = format!("corpus.md:{} {}", case.line_number, case.name);
            println!("{}", report(&location, source, &problem));
            failures += 1;
        }
    }
    println!(
        "{} queries with definitions, {} renames: {} changed the prelude, {} changed the code, \
         {} weren't followed by the prelude",
        tally.queries,
        tally.renames,
        tally.prelude_modified,
        tally.code_modified,
        tally.not_followed
    );
    assert!(
        soloed
            || (tally.queries > 100
                && tally.prelude_modified > 100
                && tally.code_modified > 100
                && tally.not_followed < tally.renames / 10),
        "too little was checked"
    );
    assert_eq!(
        failures, 0,
        "{failures} corpus queries failed. See output above."
    );
}

// -------------------------------------------------------------------------------------------------
// Annotations
// -------------------------------------------------------------------------------------------------

/// What was checked of annotations.
#[derive(Default)]
struct AnnotationTally {
    queries: usize,
    /// The queries with no result columns, where the annotation would come at the cost of other
    /// columns.
    refused: usize,
}

/// Checks the setting of annotations in the query `source`, on one of its columns (which one
/// varies with `number`) and on the query itself:
///
/// - Annotating a column gives code that compiles to the same SQL, with that annotation on that
///   column, and every other annotation as it was.
/// - Removing the annotation again gives code that compiles to the same SQL, with no annotation
///   on that column.
/// - Annotating the query gives code that compiles to the same SQL, with that annotation, and
///   removing a query annotation that was added gives back the code, byte for byte.
fn check_annotations(
    schema_json: &str,
    options: &dyn Fn() -> Options,
    source: &str,
    number: usize,
    tally: &mut AnnotationTally,
) -> Result<(), String> {
    let compiler = Compiler::new(schema_json, options()).unwrap();
    let Ok(original) = compiler.compile(source.to_string()) else {
        return Ok(());
    };
    tally.queries += 1;
    let value = AnnotationValue::Object(vec![
        ("zq".to_string(), AnnotationValue::String("a b".to_string())),
        ("n".to_string(), AnnotationValue::Number("-2.5".to_string())),
    ]);
    let workspace = open(&compiler, source)?;
    let must_modify = |outcome: Result<ModOutcome, Error>, code: &str| match outcome {
        Ok(ModOutcome::Modified(new)) => Ok(new),
        Ok(ModOutcome::Unchanged) => Err("The code is unchanged.".to_string()),
        Err(error) => Err(format!("It fails:\n{}", error.render(code))),
    };

    // The query's own annotation.
    let set = Modification::set_query_annotation(Some(value.clone()));
    let annotated = must_modify(modify(&workspace, &set)?, source)
        .map_err(|problem| format!("Annotating the query: {problem}"))?;
    let compiled = compile(&compiler, &annotated)?;
    if compiled.sql != original.sql
        || compiled.query_annotation.as_ref() != Some(&value)
        || compiled.column_annotations != original.column_annotations
    {
        return Err(format!(
            "The annotated query compiles to something else:\n{annotated}"
        ));
    }
    if original.query_annotation.is_none() {
        let remove = Modification::set_query_annotation(None);
        let restored = compiler.modify("", Code::Query(&annotated), &remove);
        let restored = must_modify(restored, &annotated)
            .map_err(|problem| format!("Removing the query's annotation: {problem}"))?;
        if restored != source {
            return Err(format!(
                "Removing the query's annotation doesn't give back the query:\n{restored}"
            ));
        }
    }

    // A column's annotation.
    let width = original.column_annotations.len();
    if width == 0 {
        return Ok(());
    }
    let column = number % width;
    let problem = |problem: String| format!("Annotating column {column}: {problem}");
    let set = Modification::set_column_annotation(column, Some(value.clone()));
    let annotated = match modify(&workspace, &set)? {
        Err(error)
            if error.kind == ErrorKind::Modification
                && error.message.contains("the query has no result columns") =>
        {
            tally.refused += 1;
            return Ok(());
        }
        outcome => must_modify(outcome, source).map_err(&problem)?,
    };
    let located = |problem: String| format!("{problem}\nThe annotated code:\n{annotated}");
    let compiled = compile(&compiler, &annotated)
        .map_err(&located)
        .map_err(&problem)?;
    let mut expected = original.column_annotations.clone();
    expected[column] = Some(value);
    if compiled.sql != original.sql
        || compiled.column_annotations != expected
        || compiled.query_annotation != original.query_annotation
    {
        return Err(problem(located(
            "The annotated code compiles to something else.".to_string(),
        )));
    }
    let remove = Modification::set_column_annotation(column, None);
    let restored = compiler.modify("", Code::Query(&annotated), &remove);
    let restored = must_modify(restored, &annotated)
        .map_err(&located)
        .map_err(&problem)?;
    let compiled = compile(&compiler, &restored)
        .map_err(&located)
        .map_err(&problem)?;
    expected[column] = None;
    if compiled.sql != original.sql || compiled.column_annotations != expected {
        return Err(problem(format!(
            "With the annotation removed, the code compiles to something else:\n{restored}"
        )));
    }
    Ok(())
}

#[test]
fn annotations_are_set_and_removed_in_a_sample_of_the_corpus() {
    let cases = load_cases();
    let soloed = has_soloed(&cases);
    let mut tally = AnnotationTally::default();
    let mut failures = 0usize;
    for (number, case) in cases.iter().enumerate() {
        // One query in three, and a different column of each.
        if number % 3 != 0 || is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let options = || build_case_options(&case.options, &case.options.dialect);
        let checked = check_annotations(
            &case.options.schema_json,
            &options,
            source,
            number / 3,
            &mut tally,
        );
        if let Err(problem) = checked {
            let location = format!("corpus.md:{} {}", case.line_number, case.name);
            println!("{}", report(&location, source, &problem));
            failures += 1;
        }
    }
    println!(
        "{} queries, of which {} have no result columns to annotate",
        tally.queries, tally.refused
    );
    assert!(
        soloed || (tally.queries > 150 && tally.refused < 10),
        "too little was checked"
    );
    assert_eq!(
        failures, 0,
        "{failures} corpus queries failed. See output above."
    );
}

// -------------------------------------------------------------------------------------------------
// Removal
// -------------------------------------------------------------------------------------------------

/// The change that removing `target` is to the database, if it's one.
fn removal_edit(target: &Target) -> Option<SchemaEdit<'_>> {
    match target {
        Target::Schema { schema } => Some(SchemaEdit::RemoveSchema { schema }),
        Target::Table { schema, table } => Some(SchemaEdit::RemoveTable { schema, table }),
        Target::Column {
            schema,
            table,
            column,
        } => Some(SchemaEdit::RemoveColumn {
            schema,
            table,
            column,
        }),
        _ => None,
    }
}

/// What came of the removals.
#[derive(Default)]
struct RemovalTally {
    queries: usize,
    removals: usize,
    modified: usize,
    unchanged: usize,
    /// The removals that the code couldn't be adapted to (a modification error).
    refused: usize,
}

impl RemovalTally {
    fn summary(&self) -> String {
        format!(
            "{} queries, {} removals: {} changed the code, {} left it unchanged, {} were refused",
            self.queries, self.removals, self.modified, self.unchanged, self.refused
        )
    }
}

/// Checks the removal of what the query `source` depends on (one dependency in `one_in`, varied
/// by `number`), with a compiler made of `schema_json` and the options that `options` builds:
///
/// - The removal never panics, and fails only with an
///   [`ErrorKind::Modification`](crate::ErrorKind::Modification) error: the code can't be
///   adapted to it.
/// - When the code is modified, the new code compiles against the database without what's
///   removed, and doesn't depend on it. It compiles against the database as it is, too, where
///   removing the same thing again leaves it unchanged.
/// - When the code is unchanged, it compiles against the database without what's removed.
fn check_removals(
    schema_json: &str,
    options: &dyn Fn() -> Options,
    source: &str,
    number: usize,
    one_in: usize,
    tally: &mut RemovalTally,
) -> Result<(), String> {
    let compiler = Compiler::new(schema_json, options()).unwrap();
    if compiler.compile(source.to_string()).is_err() {
        return Ok(());
    }
    tally.queries += 1;
    let workspace = open(&compiler, source)?;
    let request = AnalysisRequest::new().with_dependencies();
    let dependencies = analyze(&workspace, &request).dependencies.unwrap();
    let mut targets: Vec<Target> = dependencies
        .iter()
        .enumerate()
        .filter(|(index, _)| (index + number).is_multiple_of(one_in))
        .map(|(_, dependency)| dependency.target.clone())
        .collect();
    // And a column that the query doesn't depend on, of a table that it does depend on, which
    // the query does without (as when it shows every column of the table).
    targets.extend(other_column(&compiler, &dependencies, number));
    for target in &targets {
        let problem = |problem: String| format!("Removing {target:?}: {problem}");
        tally.removals += 1;
        let removal = Modification::remove(target.clone());
        let outcome = match modify(&workspace, &removal).map_err(&problem)? {
            Ok(outcome) => outcome,
            Err(error) if error.kind == ErrorKind::Modification => {
                tally.refused += 1;
                continue;
            }
            Err(error) => return Err(problem(refusal(source, &removal, &error))),
        };
        let edited;
        let without = match removal_edit(target) {
            Some(edit) => {
                edited = compiler.with_edited_schema(edit, options()).unwrap();
                &edited
            }
            None => &compiler,
        };
        let new_code = match &outcome {
            ModOutcome::Unchanged => {
                tally.unchanged += 1;
                open(without, source)
                    .map_err(|error| problem(format!("The unchanged code: {error}")))?;
                continue;
            }
            ModOutcome::Modified(new_code) => new_code,
        };
        tally.modified += 1;
        let located = |problem: String| format!("{problem}\nThe new code:\n{new_code}");
        let after = open(without, new_code)
            .map_err(&located)
            .map_err(&problem)?;
        let found = analyze(&after, &request).dependencies.unwrap();
        if found.iter().any(|dependency| dependency.target == *target) {
            return Err(problem(located("The new code still depends on it.".into())));
        }
        let again = open(&compiler, new_code)
            .map_err(|error| located(format!("Against the database as it is: {error}")))
            .map_err(&problem)?;
        match modify(&again, &removal).map_err(&problem)? {
            Ok(ModOutcome::Unchanged) => {}
            Ok(ModOutcome::Modified(code)) => {
                return Err(problem(located(format!(
                    "Removing it again changes the code again, to:\n{code}"
                ))))
            }
            Err(error) => {
                return Err(problem(located(format!(
                    "Removing it again fails:\n{}",
                    error.render(new_code)
                ))))
            }
        }
    }
    Ok(())
}

/// A column that's not among `dependencies`, of a table that is: which ones vary with `number`.
fn other_column(compiler: &Compiler, dependencies: &[Dependency], number: usize) -> Option<Target> {
    let tables: Vec<(&Vec<String>, &String)> = dependencies
        .iter()
        .filter_map(|dependency| match &dependency.target {
            Target::Table { schema, table } => Some((schema, table)),
            _ => None,
        })
        .collect();
    let (schema, table) = *tables.get(number % tables.len().max(1))?;
    let name = TableName::in_schema(schema.clone(), table.as_str());
    let found = compiler.schema().find_table(compiler.options(), &name)?;
    let mut columns: Vec<Target> = found
        .columns
        .values()
        .map(|column| Target::Column {
            schema: schema.clone(),
            table: table.clone(),
            column: column.name.clone(),
        })
        .filter(|column| !dependencies.iter().any(|d| d.target == *column))
        .collect();
    columns.sort_by_key(|column| format!("{column:?}"));
    columns.get(number % columns.len().max(1)).cloned()
}

/// Checks the removals of every other query of the corpus: those whose number is `parity`, modulo
/// two.
fn check_corpus_removals(parity: usize) {
    let cases = load_cases();
    let soloed = has_soloed(&cases);
    let mut tally = RemovalTally::default();
    let mut failures = 0usize;
    for (number, case) in cases.iter().enumerate() {
        if number % 2 != parity || is_skipped(case) || (soloed && !is_soloed(case)) {
            continue;
        }
        let source = case.args.first().expect("missing input code block");
        let options = || build_case_options(&case.options, &case.options.dialect);
        let checked = check_removals(
            &case.options.schema_json,
            &options,
            source,
            number / 2,
            REMOVE_ONE_IN,
            &mut tally,
        );
        if let Err(problem) = checked {
            let location = format!("corpus.md:{} {}", case.line_number, case.name);
            println!("{}", report(&location, source, &problem));
            failures += 1;
        }
    }
    println!("{}", tally.summary());
    assert!(
        soloed
            || (tally.queries > 250
                && tally.modified > 300
                && tally.unchanged > 200
                && tally.refused < tally.removals / 2),
        "expected to check the corpus, but checked only: {}",
        tally.summary()
    );
    assert_eq!(
        failures, 0,
        "{failures} corpus queries failed. See output above."
    );
}

/// Of the dependencies of each query, one in this many is removed.
const REMOVE_ONE_IN: usize = 3;

#[test]
fn what_corpus_queries_depend_on_is_removed_first_half() {
    check_corpus_removals(0);
}

#[test]
fn what_corpus_queries_depend_on_is_removed_second_half() {
    check_corpus_removals(1);
}

#[test]
fn what_docs_examples_depend_on_is_removed() {
    let examples = load_examples();
    let schema_json = get_test_resource("issue_schema.json");
    let mut tally = RemovalTally::default();
    let mut failures = 0usize;
    for (number, example) in examples.iter().enumerate() {
        let options = || Options {
            limit: example.limit,
            offset: example.offset,
            ..build_options(IdentifierResolution::Flexible, "postgres")
        };
        let checked = check_removals(
            &schema_json,
            &options,
            &example.source,
            number,
            REMOVE_ONE_IN,
            &mut tally,
        );
        if let Err(problem) = checked {
            println!("{}", report(&example.location(), &example.source, &problem));
            failures += 1;
        }
    }
    println!("{}", tally.summary());
    assert!(
        tally.queries > 200
            && tally.modified > 300
            && tally.unchanged > 150
            && tally.refused < tally.removals / 2,
        "expected to check the docs' examples, but checked only: {}",
        tally.summary()
    );
    assert_eq!(failures, 0, "{failures} failure(s). See output above.");
}
