//! Prints random syntax trees, and checks that each one parses back to itself.
//!
//! The trees are made by a seeded generator, so every run tests the same ones, and a failure names
//! the seed that reproduces it. The generator makes only what the parser can produce, since that is
//! all the printer promises to round-trip. Mostly, that means following the grammar's own limits:
//! a query within `#( )` only as a constant's value, a function only as an argument, an aggregate
//! function by itself only with no arguments, and no case, window function, or scoped condition
//! set on the right-hand side of a comparison. Within those limits it is as perverse as it can be,
//! with names and strings chosen to look like something else.
//!
//! By default this checks a few hundred trees of each kind. To check more, as after a change to the
//! printer or to the grammar, set `QUERYDOWN_PRINT_CASES` to the number of seeds to try.

use crate::ast::*;
use crate::print::lower::Mode;
use crate::{parse, parse_conditions, parse_definitions, parse_display, parse_sorting, print};

use super::{parse_expr, round_trip};

/// How many seeds to check for each test, unless `QUERYDOWN_PRINT_CASES` says otherwise. (A query
/// takes a while to parse in a debug build, so this is what a routine run of the tests can afford.)
const DEFAULT_CASES: u64 = 150;

fn cases() -> u64 {
    match std::env::var("QUERYDOWN_PRINT_CASES") {
        Ok(cases) => cases
            .parse()
            .expect("QUERYDOWN_PRINT_CASES should be a number"),
        Err(_) => DEFAULT_CASES,
    }
}

/// Runs `check` for each seed, with a generator and a depth of tree to make: from 1 up to
/// `max_depth`, so that there are small trees (which are quick, and easy to read when one fails)
/// along with large ones (in which everything gets inside everything else). If a check fails, this
/// names its seed.
fn for_each_seed(
    max_depth: usize,
    check: impl Fn(&mut Generator, usize) + std::panic::RefUnwindSafe,
) {
    for seed in 0..cases() {
        let depth = 1 + (seed as usize) % max_depth;
        let outcome = std::panic::catch_unwind(|| check(&mut Generator::new(seed), depth));
        if let Err(panic) = outcome {
            eprintln!("\nThe tree generated from seed {seed} (with depth {depth}) failed.\n");
            std::panic::resume_unwind(panic);
        }
    }
}

#[test]
fn generated_queries_round_trip() {
    for_each_seed(3, |generator, depth| {
        let query = generator.query(depth, true);
        round_trip(&query, parse, print::query);
    });
}

#[test]
fn generated_expressions_round_trip() {
    for_each_seed(4, |generator, depth| {
        // Several to a seed, since an expression is much quicker to check than a query.
        for _ in 0..3 {
            let expr = generator.expr(Mode::Columns, depth);
            round_trip(&expr, parse_expr, print::expr);
        }
    });
}

#[test]
fn generated_sections_round_trip() {
    for_each_seed(3, |generator, depth| {
        let conditions = ConditionSet::via_and(generator.exprs(Mode::Columns, depth, 4));
        round_trip(&conditions, parse_conditions, print::conditions);
        let sorting = generator.sorting(depth);
        round_trip(&sorting, parse_sorting, |tree| print::sorting(tree));
        let display = generator.result_columns(depth);
        round_trip(&display, parse_display, |tree| print::display(tree));
        let definitions = generator.definitions(depth);
        round_trip(&definitions, parse_definitions, print::definitions);
    });
}

/// A small pseudo-random number generator (SplitMix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number from 0 up to (but not including) `n`.
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    /// True `percent` times in a hundred.
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.below(items.len())]
    }
}

/// Names of tables and columns, which can be anything that has no backtick in it. (And, here, no
/// line break, which is printed as it is.)
const NAMES: &[&str] = &[
    "a",
    "b",
    "id",
    "title",
    "open",
    "is_open",
    "author",
    "v2",
    "café",
    "名前",
    "_x",
    "x_",
    "T11",
    "min",
    "d",
    "e",
    "f",
    "null",
    "true",
    "Due Date",
    "x y",
    "2fast",
    "a-b",
    "a.b",
    "",
    "#x",
    "it's",
    "say \"hi\"",
    "@x",
    "$",
    "a,b",
    "{",
    "(",
    "/",
    "//",
    "%count",
    "-5",
    "+",
    "é x",
    "1d",
    "\\s",
    "~",
    "?",
];

/// Names of constants, functions, and parameters, which can't be quoted.
const WORDS: &[&str] = &[
    "x", "y", "v2", "_tmp", "café", "null", "true", "count", "max", "e", "f", "s", "d", "min",
    "upper", "T11", "名前",
];

const STRINGS: &[&str] = &[
    "",
    "a",
    "foo",
    "open",
    "is_open",
    "_x",
    "café",
    "v2",
    "T11",
    "min",
    "d",
    "e",
    "f",
    "null",
    "two words",
    " ",
    "it's",
    "say \"hi\"",
    "both ' and \"",
    "'\"^",
    "'\"^#",
    "'\"^#|",
    "'\"^#|/",
    "a\nb",
    "tab\there",
    "\r\n",
    "back\\slash",
    "\\",
    "\\n",
    "ends with \\",
    "{braces}",
    "{",
    "}}",
    "a\\\nb'\"^#|{}",
    "5",
    "-5",
    "1.5",
    "1d",
    "2024-01-31",
    "a.b",
    "a..b",
    "@x",
    "@@f()",
    "#t",
    "$x",
    "//c",
    "/*c*/",
    "\u{0}",
    "\u{7f}",
    "\u{85}",
    "\u{2028}",
    "😀",
    "x:y",
    "a,b",
    "a+b",
    "%count",
    "++#x",
    "^",
    "^f\"{x}\"",
    "`",
    "`a`",
    "(",
    ")",
    "[a b]",
    "~~",
    "=>",
    "->",
    "\\\\x",
    "\\s",
    "!x",
    "?",
];

const NUMBERS: &[&str] = &[
    "0",
    "1",
    "5",
    "-5",
    "10",
    "0.5",
    "-0.25",
    "1.50",
    "-0",
    "2024",
    "7.5",
    "123456789012345678901234567890",
    "3.000",
];

struct Generator {
    rng: Rng,
}

impl Generator {
    fn new(seed: u64) -> Self {
        Generator { rng: Rng(seed) }
    }

    /// Up to `max` things.
    fn several<T>(&mut self, max: usize, mut make: impl FnMut(&mut Self) -> T) -> Vec<T> {
        let count = self.rng.below(max + 1);
        (0..count).map(|_| make(self)).collect()
    }

    fn name(&mut self) -> String {
        self.rng.pick(NAMES).to_string()
    }

    fn word(&mut self) -> String {
        self.rng.pick(WORDS).to_string()
    }

    fn string(&mut self) -> String {
        match self.rng.chance(85) {
            true => self.rng.pick(STRINGS).to_string(),
            // Or two of them together.
            false => format!("{}{}", self.rng.pick(STRINGS), self.rng.pick(STRINGS)),
        }
    }

    fn table(&mut self) -> TableName {
        let schema = match self.rng.below(10) {
            0 => vec![self.name()],
            1 => vec![self.name(), self.name()],
            _ => vec![],
        };
        TableName::in_schema(schema, self.name())
    }

    fn date(&mut self) -> Date {
        Date {
            year: self.rng.pick(&[1, 987, 2024, 2025, 9999]),
            month: 1 + self.rng.below(12) as u32,
            day: 1 + self.rng.below(28) as u32,
        }
    }

    fn duration(&mut self) -> Duration {
        let part = |rng: &mut Rng| match rng.chance(35) {
            true => rng.pick(&[
                1.0,
                2.0,
                2.5,
                34.89,
                0.1,
                0.000_000_1,
                90.0,
                1e21,
                0.3 + 0.6,
            ]),
            false => 0.0,
        };
        Duration {
            years: part(&mut self.rng),
            months: part(&mut self.rng),
            weeks: part(&mut self.rng),
            days: part(&mut self.rng),
            hours: part(&mut self.rng),
            minutes: part(&mut self.rng),
            seconds: part(&mut self.rng),
        }
    }

    fn timestamp(&mut self) -> Timestamp {
        let whole = self.rng.chance(50);
        Timestamp {
            date: self.date(),
            time: TimeOfDay {
                hour: self.rng.below(24) as u32,
                minute: self.rng.below(60) as u32,
                second: match whole {
                    true => 0,
                    false => self.rng.below(60) as u32,
                },
                microsecond: match whole {
                    true => 0,
                    false => self.rng.pick(&[0, 0, 250_000, 1, 999_999, 120_000]),
                },
            },
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Expressions
    // ---------------------------------------------------------------------------------------------

    fn exprs(&mut self, mode: Mode, depth: usize, max: usize) -> Vec<Expr> {
        self.several(max, |g| g.expr(mode, depth))
    }

    fn boxed(&mut self, mode: Mode, depth: usize) -> Box<Expr> {
        Box::new(self.expr(mode, depth))
    }

    /// An expression, read with bare words as `mode` says, with at most `depth` levels of
    /// expressions within it.
    fn expr(&mut self, mode: Mode, depth: usize) -> Expr {
        let kind = match depth {
            0 => self.leaf(mode),
            _ => self.branch(mode, depth - 1),
        };
        kind.into()
    }

    /// An expression with no expressions within it.
    fn leaf(&mut self, mode: Mode) -> ExprKind {
        match self.rng.below(12) {
            0 => ExprKind::Number(self.rng.pick(NUMBERS).to_string()),
            1 => ExprKind::Date(self.date()),
            2 => ExprKind::Timestamp(self.timestamp()),
            3 => ExprKind::Duration(self.duration()),
            4 | 5 => ExprKind::String(self.string()),
            6 => ExprKind::Variable(self.word()),
            7 | 8 => ExprKind::Path(vec![PathPartKind::Column(self.name()).into()]),
            9 => ExprKind::Path(self.path(mode, 0)),
            10 => ExprKind::Call(self.aggregate(vec![], mode, 0)),
            _ => ExprKind::ConditionSet(ConditionSet {
                conjunction: self.conjunction(),
                entries: vec![],
            }),
        }
    }

    /// An expression whose parts have at most `depth` levels of expressions within them.
    fn branch(&mut self, mode: Mode, depth: usize) -> ExprKind {
        let columns = mode == Mode::Columns;
        match self.rng.below(31) {
            0..=4 => self.leaf(mode),
            5 => ExprKind::Path(self.path(mode, depth)),
            6 => ExprKind::FormatString(self.format_string(depth)),
            7 | 8 => ExprKind::ConditionSet(self.condition_set(mode, depth)),
            9 => ExprKind::HasQuantity(HasQuantity {
                quantity: match self.rng.chance(50) {
                    true => Quantity::AtLeastOne,
                    false => Quantity::Zero,
                },
                path_parts: self.path(mode, depth),
            }),
            10 => ExprKind::Call(Call {
                name: self.word(),
                name_loc: Loc::NONE,
                dimension: FunctionDimension::Scalar,
                args: self.arguments(mode, depth, 0),
                syntax: CallSyntax::Standalone,
                order_by: vec![],
            }),
            11 | 12 => ExprKind::Call(Call {
                name: self.word(),
                name_loc: Loc::NONE,
                dimension: FunctionDimension::Scalar,
                args: self.arguments(mode, depth, 1),
                syntax: CallSyntax::Piped,
                order_by: vec![],
            }),
            13 | 14 => {
                let mut args = vec![self.expr(mode, depth)];
                args.extend(self.exprs(mode, depth, 2));
                ExprKind::Call(self.aggregate(args, mode, depth))
            }
            15 => ExprKind::Product(self.boxed(mode, depth), self.boxed(mode, depth)),
            16 => ExprKind::Quotient(self.boxed(mode, depth), self.boxed(mode, depth)),
            17 => ExprKind::Sum(self.boxed(mode, depth), self.boxed(mode, depth)),
            18 => ExprKind::Difference(self.boxed(mode, depth), self.boxed(mode, depth)),
            19..=22 => ExprKind::Comparison(Box::new(Comparison {
                left: self.side(Mode::Columns, depth),
                operator: self.operator(),
                right: self.side(Mode::Strings, depth),
            })),
            23 | 24 => ExprKind::Not(self.boxed(mode, depth)),
            25 => ExprKind::AnonymousFunctionCall(Box::new(AnonymousFunctionCall {
                params: self.params(),
                body: self.function_body(mode, depth),
                args: self.arguments(mode, depth, 1),
            })),
            // The rest can't be written on the right-hand side of a comparison.
            26 | 27 if columns => ExprKind::Case(Case {
                variants: (0..1 + self.rng.below(2))
                    .map(|_| CaseVariant {
                        condition: self.expr(mode, depth),
                        value: self.expr(mode, depth),
                    })
                    .collect(),
                fallback: self.boxed(mode, depth),
            }),
            28 if columns => ExprKind::ScopedConditionSet(ScopedConditionSet {
                path: self.path(mode, depth),
                condition_set: self.condition_set(mode, depth),
            }),
            29 if columns => ExprKind::Window(WindowFn {
                function: self.word(),
                function_loc: Loc::NONE,
                args: self.exprs(mode, depth, 2),
                partition_by: self.exprs(mode, depth, 2),
                partition_by_locs: Locs::NONE,
                order_by: self.several(2, |g| g.sort_expr(mode, depth)),
            }),
            _ => ExprKind::String(self.string()),
        }
    }

    /// The arguments of a scalar function, which can be functions themselves. At least `min`.
    fn arguments(&mut self, mode: Mode, depth: usize, min: usize) -> Vec<Expr> {
        let count = min + self.rng.below(3);
        (0..count)
            .map(|index| match index >= min && self.rng.chance(15) {
                true => ExprKind::FunctionArg(Box::new(FunctionArg {
                    params: self.params(),
                    body: self.function_body(mode, depth),
                }))
                .into(),
                // (A variable is likelier than it would be, to come before a function.)
                false if self.rng.chance(15) => ExprKind::Variable(self.word()).into(),
                false => self.expr(mode, depth),
            })
            .collect()
    }

    /// An aggregate function applied to `args` (to nothing, when it's by itself).
    fn aggregate(&mut self, args: Vec<Expr>, mode: Mode, depth: usize) -> Call {
        Call {
            name: self.word(),
            name_loc: Loc::NONE,
            dimension: FunctionDimension::Aggregate,
            args,
            syntax: CallSyntax::Piped,
            order_by: self.several(2, |g| AggregateSortExpr {
                key: match g.rng.chance(50) {
                    true => AggregateSortKey::Value,
                    false => AggregateSortKey::Expr(g.expr(mode, depth)),
                },
                direction: g.direction(),
                nulls_sort: g.nulls_sort(),
                loc: Loc::NONE,
            }),
        }
    }

    fn params(&mut self) -> Vec<String> {
        (0..1 + self.rng.below(2)).map(|_| self.word()).collect()
    }

    fn function_body(&mut self, mode: Mode, depth: usize) -> FunctionBody {
        FunctionBody {
            assignments: self.several(2, |g| Assignment {
                name: g.word(),
                expr: g.expr(mode, depth),
            }),
            expr: self.expr(mode, depth),
        }
    }

    /// A formatted string: text and expressions, with at least one expression, and never two
    /// pieces of text in a row.
    fn format_string(&mut self, depth: usize) -> Vec<FormatStringPart> {
        let mut parts = Vec::new();
        let count = 1 + self.rng.below(3);
        for index in 0..count {
            if self.rng.chance(50) {
                let text = self.string();
                if !text.is_empty() {
                    parts.push(FormatStringPart::Text(text));
                }
            }
            // Whatever is around it, an interpolated expression is read with words as columns.
            parts.push(FormatStringPart::Expr(self.expr(Mode::Columns, depth)));
            if index == count - 1 && self.rng.chance(50) {
                let text = self.string();
                if !text.is_empty() {
                    parts.push(FormatStringPart::Text(text));
                }
            }
        }
        parts
    }

    fn conjunction(&mut self) -> Conjunction {
        match self.rng.chance(50) {
            true => Conjunction::And,
            false => Conjunction::Or,
        }
    }

    fn condition_set(&mut self, mode: Mode, depth: usize) -> ConditionSet {
        ConditionSet {
            conjunction: self.conjunction(),
            entries: self.exprs(mode, depth, 3),
        }
    }

    fn path(&mut self, mode: Mode, depth: usize) -> Vec<PathPart> {
        (0..1 + self.rng.below(3))
            .map(|_| self.path_part(mode, depth))
            .collect()
    }

    fn path_part(&mut self, mode: Mode, depth: usize) -> PathPart {
        let kind = match self.rng.below(6) {
            0..=2 => PathPartKind::Column(self.name()),
            3 => PathPartKind::TableWithOne(self.table()),
            _ => PathPartKind::TableWithMany(TableWithMany {
                table: self.table(),
                table_loc: Loc::NONE,
                condition_set: match depth > 0 && self.rng.chance(40) {
                    true => self.condition_set(mode, depth - 1),
                    false => ConditionSet::default(),
                },
                condition_set_loc: Loc::NONE,
                linking_column: self.rng.chance(25).then(|| self.name()),
                linking_column_loc: Loc::NONE,
            }),
        };
        kind.into()
    }

    fn side(&mut self, mode: Mode, depth: usize) -> ComparisonSide {
        match self.rng.below(8) {
            0 => ComparisonSide::Expansion(self.condition_set(mode, depth)),
            1 => ComparisonSide::Range(Range {
                lower: self.bound(mode, depth),
                upper: self.bound(mode, depth),
            }),
            _ => ComparisonSide::Expr(self.expr(mode, depth)),
        }
    }

    fn bound(&mut self, mode: Mode, depth: usize) -> RangeBound {
        RangeBound {
            expr: self.expr(mode, depth),
            exclusivity: match self.rng.chance(30) {
                true => Exclusivity::Exclusive,
                false => Exclusivity::Inclusive,
            },
        }
    }

    fn operator(&mut self) -> Operator {
        match self.rng.below(12) {
            0 => Operator::Eq,
            1 => Operator::EqCi,
            2 => Operator::Gt,
            3 => Operator::Gte,
            4 => Operator::Lt,
            5 => Operator::Lte,
            6 => Operator::Like,
            7 => Operator::RegexMatch(RegexFlags {
                case_sensitive: self.rng.chance(50),
                multiline: self.rng.chance(50),
                dot_all: self.rng.chance(50),
            }),
            _ => Operator::Match,
        }
    }

    fn direction(&mut self) -> SortDirection {
        match self.rng.chance(40) {
            true => SortDirection::Desc,
            false => SortDirection::Asc,
        }
    }

    fn nulls_sort(&mut self) -> NullsSort {
        match self.rng.chance(30) {
            true => NullsSort::First,
            false => NullsSort::Last,
        }
    }

    // ---------------------------------------------------------------------------------------------
    // Queries
    // ---------------------------------------------------------------------------------------------

    fn sort_expr(&mut self, mode: Mode, depth: usize) -> SortExpr {
        SortExpr {
            expr: self.expr(mode, depth),
            direction: self.direction(),
            nulls_sort: self.nulls_sort(),
            loc: Loc::NONE,
            group_locs: Locs::NONE,
        }
    }

    fn sorting(&mut self, depth: usize) -> Vec<SortExpr> {
        self.several(3, |g| g.sort_expr(Mode::Columns, depth))
    }

    fn annotation(&mut self, depth: usize) -> AnnotationValue {
        // Text in an annotation can't have both kinds of quote in it, nor (here) a line break.
        let text = |g: &mut Self| loop {
            let text = match g.rng.chance(50) {
                true => g.string(),
                false => g.name(),
            };
            let both_quotes = text.contains('"') && text.contains('\'');
            if !both_quotes && !text.contains(['\n', '\r']) {
                return text;
            }
        };
        let kinds = match depth {
            0 => 5,
            _ => 8,
        };
        match self.rng.below(kinds) {
            0 => AnnotationValue::Null,
            1 => AnnotationValue::Bool(self.rng.chance(50)),
            2 => AnnotationValue::Number(self.rng.pick(NUMBERS).to_string()),
            3 | 4 => AnnotationValue::String(text(self)),
            5 => AnnotationValue::Array(self.several(3, |g| g.annotation(depth - 1))),
            _ => AnnotationValue::Object(self.several(3, |g| (text(g), g.annotation(depth - 1)))),
        }
    }

    fn annotation_object(&mut self) -> AnnotationValue {
        AnnotationValue::Object(self.several(3, |g| (g.name(), g.annotation(2))))
    }

    fn column_spec(&mut self, depth: usize) -> ColumnSpec {
        ColumnSpec {
            expr: self.expr(Mode::Columns, depth),
            alias: self.rng.chance(30).then(|| self.name()),
            column_control: match self.rng.chance(40) {
                true => ColumnControl {
                    sort: self.rng.chance(50).then(|| SortSpec {
                        ordinal: self.rng.chance(40).then(|| self.rng.below(12) as u32),
                        direction: self.direction(),
                        nulls_sort: self.nulls_sort(),
                    }),
                    group: self.rng.chance(40).then(|| GroupSpec {
                        ordinal: self.rng.chance(40).then(|| self.rng.below(12) as u32),
                    }),
                    is_partition_by: self.rng.chance(20),
                    is_hidden: self.rng.chance(20),
                },
                false => ColumnControl::default(),
            },
            annotation: self.rng.chance(20).then(|| self.annotation_object()),
            annotation_loc: Loc::NONE,
            loc: Loc::NONE,
            group_locs: Locs::NONE,
        }
    }

    fn result_columns(&mut self, depth: usize) -> Vec<ResultColumnStatement> {
        self.several(3, |g| match g.rng.chance(20) {
            true => ResultColumnStatement::Glob(ColumnGlob {
                // Mostly a path to one record, which is all that a glob written by itself can
                // follow.
                head: match g.rng.below(4) {
                    0 => g.path(Mode::Columns, depth.min(1)),
                    1 => vec![],
                    _ => g
                        .several(2, |g| match g.rng.chance(70) {
                            true => PathPartKind::Column(g.name()),
                            false => PathPartKind::TableWithOne(g.table()),
                        })
                        .into_iter()
                        .map(PathPart::from)
                        .collect(),
                },
                specs: g.several(3, |g| g.column_spec(depth.saturating_sub(1))),
                ..ColumnGlob::default()
            }),
            false => ResultColumnStatement::Spec(g.column_spec(depth)),
        })
    }

    fn transformation(&mut self, depth: usize) -> Transformation {
        Transformation {
            conditions: ConditionSet::via_and(self.exprs(Mode::Columns, depth, 3)),
            sorting: self.sorting(depth),
            result_columns: self.result_columns(depth),
        }
    }

    fn definitions(&mut self, depth: usize) -> Definitions {
        if depth == 0 {
            return Definitions::default();
        }
        let depth = depth - 1;
        Definitions {
            constants: self.several(2, |g| ConstantDef {
                name: g.word(),
                name_loc: Loc::NONE,
                expr: match g.rng.chance(25) {
                    true => ExprKind::Subquery(Box::new(g.query(depth, false))).into(),
                    false => g.expr(Mode::Columns, depth),
                },
                loc: Loc::NONE,
            }),
            functions: self.several(2, |g| FunctionDef {
                name: g.word(),
                name_loc: Loc::NONE,
                params: g.params(),
                body: g.function_body(Mode::Columns, depth),
                loc: Loc::NONE,
            }),
            custom_comparisons: self.several(1, |g| CustomComparisonDef {
                table: g.table(),
                table_loc: Loc::NONE,
                name: g.name(),
                name_loc: Loc::NONE,
                operator: g.operator(),
                param: g.word(),
                body: g.expr(Mode::Columns, depth),
                loc: Loc::NONE,
            }),
            computed_columns: self.several(2, |g| ComputedColumn {
                table: g.table(),
                table_loc: Loc::NONE,
                name: g.name(),
                name_loc: Loc::NONE,
                expr: g.expr(Mode::Columns, depth),
                loc: Loc::NONE,
            }),
            tables: self.several(1, |g| TableDef {
                name: g.name(),
                name_loc: Loc::NONE,
                query: g.query(depth, false),
                loc: Loc::NONE,
            }),
        }
    }

    /// A query. Only a `whole` query, not one within `#( )`, can have an annotation.
    fn query(&mut self, depth: usize, whole: bool) -> Query {
        let definitions = match self.rng.chance(40) {
            true => self.definitions(depth),
            false => Definitions::default(),
        };
        let stages = 1 + self.rng.below(5).saturating_sub(2);
        Query {
            definitions,
            base_table: self.table(),
            base_table_loc: Loc::NONE,
            transformations: (0..stages).map(|_| self.transformation(depth)).collect(),
            unions: match self.rng.chance(25) {
                true => self.several(2, |g| UnionMember {
                    base_table: g.table(),
                    base_table_loc: Loc::NONE,
                    transformation: g.transformation(depth),
                }),
                false => vec![],
            },
            annotation: (whole && self.rng.chance(25)).then(|| self.annotation_object()),
            annotation_loc: Loc::NONE,
        }
    }
}
