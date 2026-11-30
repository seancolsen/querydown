//! Prints trees that were put together by hand: with every awkward name and string in every place
//! that one can stand, and with what the parser never produces.

use crate::ast::*;
use crate::{parse, parse_conditions, parse_display, print};

use super::{parse_expr, round_trip};

fn column(name: &str) -> Expr {
    ExprKind::Path(vec![PathPartKind::Column(name.to_string()).into()]).into()
}

fn string(text: &str) -> Expr {
    ExprKind::String(text.to_string()).into()
}

fn number(number: &str) -> Expr {
    ExprKind::Number(number.to_string()).into()
}

fn compare(left: Expr, right: Expr) -> Expr {
    ExprKind::Comparison(Box::new(Comparison {
        left: ComparisonSide::Expr(left),
        operator: Operator::Match,
        right: ComparisonSide::Expr(right),
    }))
    .into()
}

fn not(negated: Expr) -> Expr {
    ExprKind::Not(Box::new(negated)).into()
}

/// The places that an expression can stand, as far as bare words go: by itself (after a `$`), as a
/// condition, after a `!`, on each side of a comparison, and on the left of a comparison that is
/// itself on the right of one.
fn in_each_position(expr: &Expr) -> [String; 6] {
    let condition = |entry: Expr| {
        let conditions = ConditionSet::via_and(vec![entry]);
        round_trip(&conditions, parse_conditions, print::conditions)
    };
    [
        round_trip(expr, parse_expr, print::expr),
        condition(expr.clone()),
        condition(not(expr.clone())),
        condition(compare(expr.clone(), number("1"))),
        condition(compare(number("1"), expr.clone())),
        condition(compare(number("1"), compare(expr.clone(), number("2")))),
    ]
}

#[test]
fn a_string_in_each_position() {
    let printed = |text: &str| in_each_position(&string(text));
    // A word of ASCII letters and digits is bare as a condition, after a `!`, and on the right.
    assert_eq!(
        printed("open"),
        [
            "\"open\"",
            "open",
            "!open",
            "\"open\":1",
            "1:open",
            "1:(\"open\":2)"
        ]
    );
    // Any other name is bare only on the right.
    for name in ["is_open", "café", "_x", "名前"] {
        let quoted = format!("\"{name}\"");
        assert_eq!(
            printed(name),
            [
                quoted.clone(),
                quoted.clone(),
                format!("!{quoted}"),
                format!("{quoted}:1"),
                format!("1:{name}"),
                format!("1:({quoted}:2)")
            ]
        );
    }
    // And anything else never is.
    for text in [
        "",
        "two words",
        "5",
        "-5",
        "1d",
        "a.b",
        "@x",
        "#t",
        "++x",
        "é x",
    ] {
        let quoted = format!("\"{text}\"");
        assert_eq!(
            printed(text),
            [
                quoted.clone(),
                quoted.clone(),
                format!("!{quoted}"),
                format!("{quoted}:1"),
                format!("1:{quoted}"),
                format!("1:({quoted}:2)")
            ]
        );
    }
}

#[test]
fn a_column_in_each_position() {
    let printed = |name: &str| in_each_position(&column(name));
    // A word is quoted wherever it would be a string.
    assert_eq!(
        printed("open"),
        [
            "open",
            "`open`",
            "!`open`",
            "open:1",
            "1:`open`",
            "1:(open:2)"
        ]
    );
    // Any other name is a string only on the right.
    for name in ["is_open", "café", "_x", "名前"] {
        assert_eq!(
            printed(name),
            [
                name.to_string(),
                name.to_string(),
                format!("!{name}"),
                format!("{name}:1"),
                format!("1:`{name}`"),
                format!("1:({name}:2)")
            ]
        );
    }
    // And a name that isn't one is quoted everywhere.
    for name in [
        "", "Due Date", "2fast", "a-b", "a.b", "#x", "it's", "\"", "{", "//", "%", "é x",
    ] {
        let quoted = format!("`{name}`");
        assert_eq!(
            printed(name),
            [
                quoted.clone(),
                quoted.clone(),
                format!("!{quoted}"),
                format!("{quoted}:1"),
                format!("1:{quoted}"),
                format!("1:({quoted}:2)")
            ]
        );
    }
}

#[test]
fn every_kind_of_string_survives() {
    let texts = [
        "",
        " ",
        "it's",
        "say \"hi\"",
        "both ' and \"",
        "'\"^",
        "'\"^#",
        "'\"^#|",
        "'\"^#|/",
        "line\nbreak",
        "\r\n",
        "tab\there",
        "back\\slash",
        "\\",
        "ends with \\",
        "\\n isn't a line break",
        "{braces}",
        "{{",
        "}",
        "//not a comment",
        "/*nor this*/",
        "\u{0}",
        "\u{7f}",
        "\u{85}",
        "\u{2028}\u{2029}",
        "😀 é 名前",
        "everything: '\"^#|/\\\n\t{}",
    ];
    for text in texts {
        in_each_position(&string(text));
        // As text in a formatted string, around an expression.
        let before = FormatStringPart::Text(text.to_string());
        let code = FormatStringPart::Expr(column("x"));
        if !text.is_empty() {
            let formatted: Expr = ExprKind::FormatString(vec![before.clone(), code.clone()]).into();
            in_each_position(&formatted);
            let formatted: Expr = ExprKind::FormatString(vec![code.clone(), before, code]).into();
            in_each_position(&formatted);
        }
        // And within an expression that a formatted string interpolates.
        let formatted: Expr =
            ExprKind::FormatString(vec![FormatStringPart::Expr(string(text))]).into();
        in_each_position(&formatted);
    }
}

#[test]
fn every_kind_of_name_survives() {
    let names = [
        "a",
        "open",
        "is_open",
        "café",
        "名前",
        "_",
        "Due Date",
        "",
        " ",
        "2fast",
        "5",
        "-5",
        "1d",
        "a-b",
        "a.b",
        "a/b",
        "#x",
        "@x",
        "$",
        "it's",
        "say \"hi\"",
        "{",
        "(",
        ")",
        "//",
        "/*",
        "*",
        "%count",
        "+",
        "\\s",
        "~",
        "?",
        "!",
        ":",
        ",",
        "..",
        "é x",
        "T11",
        "min",
        "null",
    ];
    for name in names {
        let table = TableName::in_schema(vec![name.to_string()], name);
        let part = |kind: PathPartKind| PathPart::from(kind);
        let many = |condition_set: ConditionSet| {
            part(PathPartKind::TableWithMany(TableWithMany {
                table: table.clone(),
                table_loc: Loc::NONE,
                condition_set,
                condition_set_loc: Loc::NONE,
                linking_column: Some(name.to_string()),
                linking_column_loc: Loc::NONE,
            }))
        };
        // In a path, as each kind of part; and as the path that a `++` is about.
        let path = vec![
            part(PathPartKind::Column(name.to_string())),
            many(ConditionSet::via_and(vec![column(name)])),
            part(PathPartKind::TableWithOne(table.clone())),
            part(PathPartKind::TableWithOne(TableName::new(name))),
            many(ConditionSet::default()),
            part(PathPartKind::Column(name.to_string())),
        ];
        in_each_position(&ExprKind::Path(path.clone()).into());
        in_each_position(
            &ExprKind::HasQuantity(HasQuantity {
                quantity: Quantity::Zero,
                path_parts: vec![part(PathPartKind::Column(name.to_string()))],
            })
            .into(),
        );
        // As the path of a scoped condition set, which may end with any kind of part.
        for end in 1..=path.len() {
            let scoped = ExprKind::ScopedConditionSet(ScopedConditionSet {
                path: path[..end].to_vec(),
                condition_set: ConditionSet::via_or(vec![column(name)]),
            });
            round_trip(&scoped.into(), parse_expr, print::expr);
        }
        // As a base table, a divided table, an alias, the head of a glob, and in definitions.
        let spec = ColumnSpec {
            expr: ExprKind::Quotient(
                Box::new(ExprKind::Path(vec![many(ConditionSet::default())]).into()),
                Box::new(column(name)),
            )
            .into(),
            alias: Some(name.to_string()),
            column_control: ColumnControl::default(),
            annotation: None,
            annotation_loc: Loc::NONE,
            loc: Loc::NONE,
            group_locs: Locs::NONE,
        };
        let glob = ColumnGlob {
            head: vec![
                part(PathPartKind::Column(name.to_string())),
                part(PathPartKind::TableWithOne(table.clone())),
            ],
            specs: vec![spec.clone()],
            ..ColumnGlob::default()
        };
        let mut query = Query::from_parts(
            table.clone(),
            Definitions {
                custom_comparisons: vec![CustomComparisonDef {
                    table: table.clone(),
                    table_loc: Loc::NONE,
                    name: name.to_string(),
                    name_loc: Loc::NONE,
                    operator: Operator::Match,
                    param: "x".to_string(),
                    body: column(name),
                    loc: Loc::NONE,
                }],
                computed_columns: vec![ComputedColumn {
                    table: table.clone(),
                    table_loc: Loc::NONE,
                    name: name.to_string(),
                    name_loc: Loc::NONE,
                    expr: column(name),
                    loc: Loc::NONE,
                }],
                tables: vec![TableDef {
                    name: name.to_string(),
                    name_loc: Loc::NONE,
                    query: Query::from_parts(
                        name,
                        Definitions::default(),
                        ConditionSet::default(),
                        vec![],
                        vec![],
                    ),
                    loc: Loc::NONE,
                }],
                ..Definitions::default()
            },
            ConditionSet::default(),
            vec![],
            vec![
                ResultColumnStatement::Spec(spec),
                ResultColumnStatement::Glob(glob),
            ],
        );
        query.unions = vec![UnionMember {
            base_table: TableName::new(name),
            base_table_loc: Loc::NONE,
            transformation: Transformation::default(),
        }];
        round_trip(&query, parse, print::query);
    }
}

#[test]
fn durations_survive() {
    let values = [
        0.0,
        1.0,
        0.5,
        34.89,
        0.1,
        0.1 + 0.2,
        1.0 / 3.0,
        1e-7,
        1e21,
        f64::MAX,
        f64::MIN_POSITIVE,
        123_456_789.123_456_79,
    ];
    for (index, value) in values.iter().enumerate() {
        let other = values[(index + 1) % values.len()];
        let durations = [
            Duration {
                years: *value,
                ..Duration::default()
            },
            Duration {
                seconds: *value,
                ..Duration::default()
            },
            Duration {
                months: *value,
                minutes: other,
                ..Duration::default()
            },
            Duration {
                years: *value,
                months: other,
                weeks: *value,
                days: other,
                hours: *value,
                minutes: other,
                seconds: *value,
            },
        ];
        for duration in durations {
            in_each_position(&ExprKind::Duration(duration).into());
        }
    }
}

#[test]
fn a_query_assembled_from_sections_round_trips() {
    let query = Query::from_parts(
        "issues",
        crate::parse_definitions("@me = 7").unwrap(),
        parse_conditions("author:@me dashboard").unwrap(),
        crate::parse_sorting("\\\\created_at \\d").unwrap(),
        parse_display("$id $title").unwrap(),
    );
    let printed = round_trip(&query, parse, print::query);
    assert_eq!(
        printed,
        "@me = 7 #issues author:@me dashboard \\\\created_at \\d $id $title"
    );
}

#[test]
fn conditions_joined_by_or_are_printed_as_one_condition() {
    // The conditions of a query are joined by `AND`, so these parse back as one entry of that.
    let conditions = ConditionSet::via_or(vec![string("foo"), column("bar")]);
    let printed = print::conditions(&conditions);
    assert_eq!(printed, "[foo `bar`]");
    let expected = ConditionSet::via_and(vec![ExprKind::ConditionSet(conditions).into()]);
    assert_eq!(parse_conditions(&printed).unwrap(), expected);
}

/// A name within backticks, and text in an annotation, are raw: there is no way to escape a line
/// break in one. So it's printed as it is, which is the one way that a line break gets into the
/// output.
#[test]
fn a_line_break_that_cannot_be_escaped_is_printed_as_it_is() {
    let check = |source: &str| {
        let display = parse_display(source).unwrap();
        let printed = print::display(&display);
        assert_eq!(printed, source);
        assert_eq!(parse_display(&printed).unwrap(), display);
    };
    check("$`two\nlines` -> `an\nalias`");
    check("$a @{\"a\nkey\":\"a\nvalue\"}");
    // In a string, it's escaped.
    assert_eq!(
        print::display(&parse_display("$\"two\nlines\"").unwrap()),
        "$^e\"two\\nlines\""
    );
}

/// A tree that says what no code can say is still printed, as the nearest thing that can be
/// written. These only check that printing doesn't panic, and show what is printed.
#[test]
fn trees_that_the_parser_never_produces_are_printed_anyway() {
    let case = || -> Expr {
        ExprKind::Case(Case {
            variants: vec![CaseVariant {
                condition: column("a"),
                value: number("1"),
            }],
            fallback: Box::new(number("2")),
        })
        .into()
    };
    let call = |syntax, dimension, args| -> Expr {
        ExprKind::Call(Call {
            name: "f".to_string(),
            name_loc: Loc::NONE,
            dimension,
            args,
            syntax,
            order_by: vec![],
        })
        .into()
    };
    let body = || FunctionBody {
        assignments: vec![],
        expr: number("1"),
    };
    let function = || -> Expr {
        ExprKind::FunctionArg(Box::new(FunctionArg {
            params: vec!["x".to_string()],
            body: body(),
        }))
        .into()
    };
    let query = || {
        Query::from_parts(
            "t",
            Definitions::default(),
            ConditionSet::default(),
            vec![],
            vec![],
        )
    };
    let duration = |seconds| -> Expr {
        ExprKind::Duration(Duration {
            seconds,
            ..Duration::default()
        })
        .into()
    };
    let text = |text: &str| AnnotationValue::String(text.to_string());

    // A case on the right-hand side of a comparison, where there's no such thing.
    assert_eq!(
        print::expr(&compare(column("a"), case())),
        "a:? `a` ~ 1 ~~ 2"
    );
    // A function, and a query, that aren't where one can be.
    assert_eq!(print::expr(&function()), "@x => 1");
    assert_eq!(
        print::expr(&ExprKind::Subquery(Box::new(query())).into()),
        "#(#t)"
    );
    assert_eq!(
        print::expr(&ExprKind::Sum(Box::new(function()), Box::new(number("2"))).into()),
        "(@x => 1)+2"
    );
    // Calls that can't be written as they are.
    use {CallSyntax::*, FunctionDimension::*};
    assert_eq!(print::expr(&call(Piped, Scalar, vec![])), "@@f()");
    assert_eq!(
        print::expr(&call(Standalone, Aggregate, vec![number("1")])),
        "@@f(1)"
    );
    assert_eq!(print::expr(&call(Piped, Aggregate, vec![])), "%f");
    let applied = ExprKind::AnonymousFunctionCall(Box::new(AnonymousFunctionCall {
        params: vec![],
        body: body(),
        args: vec![],
    }));
    assert_eq!(print::expr(&applied.into()), "|(=> 1)");
    // A formatted string with nothing interpolated, and literals that aren't.
    let formatted = ExprKind::FormatString(vec![FormatStringPart::Text("{a}".to_string())]);
    assert_eq!(print::expr(&formatted.into()), "^\"{a}\"");
    assert_eq!(print::expr(&number("one")), "one");
    assert_eq!(print::expr(&duration(f64::NAN)), "NaNs");
    assert_eq!(print::expr(&duration(-1.0)), "-1s");
    assert_eq!(
        print::expr(&ExprKind::Variable("not a name".to_string()).into()),
        "@not a name"
    );
    assert_eq!(print::expr(&ExprKind::Path(vec![]).into()), "");
    // Names and text that can't be quoted.
    assert_eq!(print::identifier("a`b"), "`a`b`");
    assert_eq!(print::annotation(&text("both ' and \"")), "'both ' and \"'");
    assert_eq!(
        print::annotation(&AnnotationValue::Number("one".to_string())),
        "one"
    );
    // A query with no stages, and an annotation that isn't an object.
    let mut empty = query();
    empty.transformations.clear();
    empty.annotation = Some(text("x"));
    assert_eq!(print::query(&empty), "#t \\\\\\x");
}
