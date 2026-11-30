use std::fmt;
use std::ops::Deref;

use serde::de::{MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::{Position, Section, Span};
use crate::tokens::LITERAL_NULL;

/// Where a syntax tree node was written in the source: its [`Span`], plus the [`Section`] of the
/// query whose text that span is relative to (for a query parsed in sections).
///
/// A node that wasn't parsed from source — e.g. one assembled by a consumer, or synthesized by the
/// compiler — has no location ([`Loc::NONE`]). The compiler uses locations to report where a
/// compile error is.
///
/// Locations are metadata about a tree rather than part of its meaning, so **all locations compare
/// equal**: two trees are equal when they say the same thing, wherever and however they were
/// written.
///
/// Every node of a tree has a location, so they are stored compactly (in 32-bit numbers, which
/// limits a located source to 4 GiB).
#[derive(Clone, Copy, Default)]
pub struct Loc(Option<CompactSpan>);

#[derive(Clone, Copy)]
struct CompactSpan {
    start: CompactPosition,
    end: CompactPosition,
    section: Option<Section>,
}

#[derive(Clone, Copy)]
struct CompactPosition {
    offset: u32,
    line: u32,
    column: u32,
}

impl From<Position> for CompactPosition {
    fn from(position: Position) -> Self {
        let compact = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        CompactPosition {
            offset: compact(position.offset),
            line: compact(position.line),
            column: compact(position.column),
        }
    }
}

impl From<CompactPosition> for Position {
    fn from(position: CompactPosition) -> Self {
        Position {
            offset: position.offset as usize,
            line: position.line as usize,
            column: position.column as usize,
        }
    }
}

impl Loc {
    /// The location of a node that wasn't written in the source.
    pub const NONE: Loc = Loc(None);

    pub fn new(span: Span, section: Option<Section>) -> Self {
        Loc(Some(CompactSpan {
            start: span.start.into(),
            end: span.end.into(),
            section,
        }))
    }

    pub fn span(&self) -> Option<Span> {
        self.0.map(|compact| Span {
            start: compact.start.into(),
            end: compact.end.into(),
        })
    }

    /// The section of the query that [`span`](Self::span) is relative to, or `None` for a whole
    /// query (or a node with no location).
    pub fn section(&self) -> Option<Section> {
        self.0.and_then(|compact| compact.section)
    }

    /// The location from the start of `self` to the end of `end`, e.g. covering both operands of a
    /// binary operator. If either has no location, this is the other's.
    pub fn to(self, end: Loc) -> Loc {
        match (self.0, end.0) {
            (Some(start), Some(end)) => Loc(Some(CompactSpan {
                end: end.end,
                ..start
            })),
            (Some(_), None) => self,
            (None, _) => end,
        }
    }
}

impl PartialEq for Loc {
    /// Always true; see the [type documentation](Loc).
    fn eq(&self, _: &Loc) -> bool {
        true
    }
}

impl fmt::Debug for Loc {
    /// A compact `line:column-line:column` form, to keep the debug output of a tree readable.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(CompactSpan {
            start,
            end,
            section,
        }) = self.0
        else {
            return f.write_str("Loc(none)");
        };
        write!(
            f,
            "Loc({}:{}-{}:{}",
            start.line, start.column, end.line, end.column
        )?;
        if let Some(section) = section {
            write!(f, " in {section:?}")?;
        }
        f.write_str(")")
    }
}

/// A list of locations that a node keeps besides its own, for what was written in the source but
/// has no node of its own in the syntax tree.
///
/// Mostly, these are the nesting groups that a node was written within, outermost first: e.g. for
/// the `$name` of `$project.( $owner.( $name ) )`, the location of the whole `$project.( … )`
/// statement and then that of `$owner.( … )`. The parser turns a nesting group into the flat
/// statements it stands for (`$project.owner.name`), so this is all that remains of the group.
///
/// The list is empty for a node that wasn't parsed from source.
///
/// Like a [`Loc`], it is metadata rather than part of the tree's meaning, so **all `Locs` compare
/// equal**: a statement written in a group equals the same statement written out flat.
#[derive(Clone, Default)]
pub struct Locs(Vec<Loc>);

impl Locs {
    /// No locations.
    pub const NONE: Locs = Locs(Vec::new());

    /// The locations of a node's enclosing groups when it's within one more, written at `outer`
    /// around those it's already in.
    pub fn within(mut self, outer: Loc) -> Self {
        self.0.insert(0, outer);
        self
    }
}

impl From<Vec<Loc>> for Locs {
    fn from(locs: Vec<Loc>) -> Self {
        Locs(locs)
    }
}

impl Deref for Locs {
    type Target = [Loc];

    fn deref(&self) -> &[Loc] {
        &self.0
    }
}

impl PartialEq for Locs {
    /// Always true; see the [type documentation](Locs).
    fn eq(&self, _: &Locs) -> bool {
        true
    }
}

impl fmt::Debug for Locs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.iter()).finish()
    }
}

/// A value in Querydown's JSON-like annotation sub-language. Used to carry arbitrary,
/// application-defined annotations for result columns from the source code through to the compiler
/// output, separate from the generated SQL.
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationValue {
    Null,
    Bool(bool),
    /// The number is kept as a string (like [`ExprKind::Number`]) so that we preserve the exact way it
    /// was written. It is serialized as a JSON number.
    Number(String),
    String(String),
    Array(Vec<AnnotationValue>),
    /// Object entries are stored in a `Vec` (rather than a map) so that key order is preserved in
    /// the serialized output.
    Object(Vec<(String, AnnotationValue)>),
}

impl Serialize for AnnotationValue {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            AnnotationValue::Null => serializer.serialize_none(),
            AnnotationValue::Bool(b) => serializer.serialize_bool(*b),
            AnnotationValue::Number(n) => {
                let number: serde_json::Number = n.parse().map_err(serde::ser::Error::custom)?;
                number.serialize(serializer)
            }
            AnnotationValue::String(s) => serializer.serialize_str(s),
            AnnotationValue::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            AnnotationValue::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                for (key, value) in entries {
                    map.serialize_entry(key, value)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for AnnotationValue {
    /// Reads a value from its JSON form: the reverse of how it's serialized. A number is kept as
    /// the plainest way of writing it (`100`, `-2.5`), without an exponent, and the entries of an
    /// object stay in order.
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ValueVisitor;

        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = AnnotationValue;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_unit<E>(self) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::Null)
            }

            fn visit_none<E>(self) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::Null)
            }

            fn visit_some<D>(self, deserializer: D) -> Result<AnnotationValue, D::Error>
            where
                D: Deserializer<'de>,
            {
                AnnotationValue::deserialize(deserializer)
            }

            fn visit_bool<E>(self, value: bool) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::Number(value.to_string()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::Number(value.to_string()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<AnnotationValue, E>
            where
                E: serde::de::Error,
            {
                if !value.is_finite() {
                    return Err(E::custom("a number in an annotation must be finite"));
                }
                // A float is displayed in full, never with an exponent, which is how a number
                // is written in an annotation.
                Ok(AnnotationValue::Number(value.to_string()))
            }

            fn visit_str<E>(self, value: &str) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::String(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<AnnotationValue, E> {
                Ok(AnnotationValue::String(value))
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<AnnotationValue, A::Error>
            where
                A: SeqAccess<'de>,
            {
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(AnnotationValue::Array(items))
            }

            fn visit_map<A>(self, mut map: A) -> Result<AnnotationValue, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some(entry) = map.next_entry::<String, AnnotationValue>()? {
                    entries.push(entry);
                }
                Ok(AnnotationValue::Object(entries))
            }
        }

        deserializer.deserialize_any(ValueVisitor)
    }
}

/// The name of a table as written after a `#` (or a `>>`): `issues` for a table in the current
/// schema, or `/sales/orders` for the table `orders` in the schema `sales`.
///
/// The schema is a path, because a database may nest its schemas: in DuckDB, `/archive/main/orders`
/// is the table `orders` in the schema `main` of the attached database `archive`.
///
/// A plain name converts into a `TableName` in the current schema, and a `TableName` compares equal
/// to a string when it's in the current schema and has that name, so that a table can still be
/// named (and checked) with a string where no schema is involved.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct TableName {
    /// The names of the schema that the table is in, outermost first: `["sales"]` for
    /// `/sales/orders`. Empty for a table in the current schema.
    pub schema: Vec<String>,
    pub name: String,
}

impl TableName {
    /// The table `name` in the current schema.
    pub fn new(name: impl Into<String>) -> Self {
        TableName {
            schema: vec![],
            name: name.into(),
        }
    }

    /// The table `name` in `schema` (outermost first). With an empty `schema`, this is the table in
    /// the current schema.
    pub fn in_schema(schema: Vec<String>, name: impl Into<String>) -> Self {
        TableName {
            schema,
            name: name.into(),
        }
    }

    /// Whether the name includes a schema, i.e. it was written as `/schema/table`.
    pub fn has_schema(&self) -> bool {
        !self.schema.is_empty()
    }
}

impl From<String> for TableName {
    fn from(name: String) -> Self {
        TableName::new(name)
    }
}

impl From<&str> for TableName {
    fn from(name: &str) -> Self {
        TableName::new(name)
    }
}

impl PartialEq<str> for TableName {
    /// Whether this is the table named `other` in the current schema.
    fn eq(&self, other: &str) -> bool {
        self.schema.is_empty() && self.name == other
    }
}

impl PartialEq<&str> for TableName {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl PartialEq<String> for TableName {
    fn eq(&self, other: &String) -> bool {
        self == other.as_str()
    }
}

impl fmt::Display for TableName {
    /// The name as written in Querydown without its `#` and without any backticks: `issues`, or
    /// `/sales/orders`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for schema in &self.schema {
            write!(f, "/{schema}")?;
        }
        if self.has_schema() {
            f.write_str("/")?;
        }
        f.write_str(&self.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// The definitions (constants, functions, custom comparisons, computed columns, and user-defined
    /// tables) written before the base table.
    pub definitions: Definitions,
    pub base_table: TableName,
    /// Where the base table was named (e.g. `#issues`).
    pub base_table_loc: Loc,
    /// The stages of the query's pipeline, separated by `~~~`. The first applies to the base table
    /// (and, together with it, forms the first member of any [union](Query::unions)); each later
    /// stage applies to the result of the stage before.
    pub transformations: Vec<Transformation>,
    /// The further queries of a union, each written after a `+++`. Their results are combined (via
    /// SQL `UNION ALL`) with the result of the first stage — the base table and the first
    /// transformation. A union binds more tightly than a pipeline: the union is performed first,
    /// and the later stages of [`transformations`](Query::transformations) then apply to its
    /// result. Empty when the query has no union.
    pub unions: Vec<UnionMember>,
    /// The query-level annotation written at the very end of the query, e.g. `\\\{foo:100}`. Like
    /// a column annotation, it is passed through to the compiler output uninterpreted. Only a whole
    /// query has one: a subquery (`#( ... )`) never does.
    pub annotation: Option<AnnotationValue>,
    /// Where the query-level annotation was written: the whole of it, from its `\\\` through its
    /// closing `}`. [`Loc::NONE`] when there is none.
    pub annotation_loc: Loc,
}

impl Query {
    /// Assembles a [`Query`] from independently-parsed sections plus a base table.
    ///
    /// This is the reassembly counterpart to parsing each section of a query in isolation (see the
    /// `parse_definitions`, `parse_conditions`, `parse_sorting`, and `parse_display` functions in
    /// the crate root). It bundles the `conditions`, `sorting`, and `display` sections into a single
    /// [`Transformation`], which — together with the `definitions` and `base_table` — forms a
    /// complete query ready to be handed to the compiler.
    ///
    /// The base table is supplied separately because it is not part of any of the four sections; in
    /// a multi-input UI it is typically chosen on its own (e.g. via a dropdown) rather than typed.
    /// It therefore has no location.
    ///
    /// The query has no [annotation](Query::annotation): the sections have no place to write one,
    /// and an application that splits a query into sections can keep its own query-level data
    /// alongside them.
    pub fn from_parts(
        base_table: impl Into<TableName>,
        definitions: Definitions,
        conditions: ConditionSet,
        sorting: Vec<SortExpr>,
        display: Vec<ResultColumnStatement>,
    ) -> Self {
        Query {
            definitions,
            base_table: base_table.into(),
            base_table_loc: Loc::NONE,
            transformations: vec![Transformation {
                conditions,
                sorting,
                result_columns: display,
            }],
            unions: vec![],
            annotation: None,
            annotation_loc: Loc::NONE,
        }
    }
}

/// The definitions that may precede a query's base table. Each kind shares the same position in the
/// source (before the base table) and may be parsed on its own via the crate-root
/// `parse_definitions` function.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Definitions {
    /// User-defined constant definitions, written as `@name = expr` before the base table. Each
    /// binds a name to an expression whose value is inlined wherever the constant is referenced.
    pub constants: Vec<ConstantDef>,
    /// User-defined function definitions, written as `@@name = @param => body` before the base
    /// table. Each is a scalar function that can be applied (by name) like a built-in function.
    pub functions: Vec<FunctionDef>,
    /// User-defined custom comparison definitions, written as `#table.name:@param = body` before
    /// the base table. Each defines a named comparison, scoped to a table, that can be used (by
    /// name) like a real column on the left-hand side of a comparison.
    pub custom_comparisons: Vec<CustomComparisonDef>,
    /// Computed column definitions, written before the base table. Each defines a named expression
    /// scoped to a table, which can then be referenced (by name) like a real column elsewhere in the
    /// query — including within the definitions of later computed columns.
    pub computed_columns: Vec<ComputedColumn>,
    /// User-defined table definitions, written as `#name = #( query )` before the base table. Each
    /// names a subquery that can then be used as the base table of the query (or of a later
    /// user-defined table). Compiles to a CTE.
    pub tables: Vec<TableDef>,
}

/// A user-defined table definition, written as `#name = #( query )` before the query's base table.
/// The named subquery is compiled to a CTE that can be used as a base table by name.
#[derive(Debug, Clone, PartialEq)]
pub struct TableDef {
    pub name: String,
    /// Where the name was written, without its `#` (but with its backticks, when it's quoted).
    pub name_loc: Loc,
    pub query: Query,
    /// Where the whole definition was written, from its `#` through the `)` that closes its query.
    pub loc: Loc,
}

/// A computed column definition, written as `#table.name = expr` before the query's base table.
#[derive(Debug, Clone, PartialEq)]
pub struct ComputedColumn {
    pub table: TableName,
    /// Where the table was named (the `#table` before the `.`).
    pub table_loc: Loc,
    pub name: String,
    /// Where the name was written (with its backticks, when it's quoted).
    pub name_loc: Loc,
    pub expr: Expr,
    /// Where the whole definition was written, from its `#` through the end of its expression.
    pub loc: Loc,
}

/// A user-defined constant definition, written as `@name = expr` before the query's base table. The
/// constant's value is inlined into the generated SQL wherever the constant is referenced (as
/// `@name`).
#[derive(Debug, Clone, PartialEq)]
pub struct ConstantDef {
    pub name: String,
    /// Where the name was written, without its `@`.
    pub name_loc: Loc,
    pub expr: Expr,
    /// Where the whole definition was written, from its `@` through the end of its value.
    pub loc: Loc,
}

/// A user-defined function definition, written as `@@name = @param1 @param2 => body` before the
/// query's base table. The function is a scalar function: when applied, its arguments are bound to
/// the parameters and its body is inlined into the generated SQL.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionDef {
    pub name: String,
    /// Where the name was written, without its `@@`.
    pub name_loc: Loc,
    /// Parameter names, without the `@` sigil, in order.
    pub params: Vec<String>,
    pub body: FunctionBody,
    /// Where the whole definition was written, from its `@@` through the end of its body.
    pub loc: Loc,
}

/// The body of a [`FunctionDef`]: zero or more local assignments followed by a single result
/// expression. The assignments and the result expression may reference the function's parameters as
/// well as any earlier assignments.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionBody {
    pub assignments: Vec<Assignment>,
    pub expr: Expr,
}

/// A local assignment within a function body, written as `@name = expr`. It binds a name to an
/// expression for use later in the same function body.
#[derive(Debug, Clone, PartialEq)]
pub struct Assignment {
    pub name: String,
    pub expr: Expr,
}

/// A user-defined custom comparison definition, written as `#table.name:@param = body` before the
/// query's base table. When `name` is used on the left-hand side of a comparison against a value,
/// the value is bound to `param` and `body` is expanded in its place.
#[derive(Debug, Clone, PartialEq)]
pub struct CustomComparisonDef {
    pub table: TableName,
    /// Where the table was named (the `#table` before the `.`).
    pub table_loc: Loc,
    pub name: String,
    /// Where the name was written (with its backticks, when it's quoted).
    pub name_loc: Loc,
    /// The operator used in the definition (between the name and the parameter). Whether a call may
    /// use a different operator depends on this and on the operators used within `body`.
    pub operator: Operator,
    /// The parameter name, without the `@` sigil.
    pub param: String,
    pub body: Expr,
    /// Where the whole definition was written, from its `#` through the end of its body.
    pub loc: Loc,
}

/// A query written after a `+++`, whose result is combined with those of the queries before it in a
/// union. It has its own base table and a single stage, but shares the enclosing query's
/// definitions.
#[derive(Debug, Clone, PartialEq)]
pub struct UnionMember {
    pub base_table: TableName,
    /// Where the base table was named (e.g. `#issues`).
    pub base_table_loc: Loc,
    pub transformation: Transformation,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Transformation {
    pub conditions: ConditionSet,
    pub sorting: Vec<SortExpr>,
    pub result_columns: Vec<ResultColumnStatement>,
}

/// A standalone sorting expression, written with the `\\` prefix outside of the result columns,
/// e.g. `\\created_at \d`. The order in which these are listed defines their sort precedence.
#[derive(Debug, Clone, PartialEq)]
pub struct SortExpr {
    pub expr: Expr,
    pub direction: SortDirection,
    pub nulls_sort: NullsSort,
    /// Where the whole entry was written, including its flags: from its `\\` prefix for a standalone
    /// sorting expression (`\\created_at \d`), or from its expression for an entry of a window
    /// definition (the `date\sd` of `%%(account\p date\sd)`).
    pub loc: Loc,
    /// For a sorting expression written within a scoped sorting group, like the `\\name` of
    /// `\\project.( \\name \\id )`: where each enclosing group was written (the whole of it, from
    /// its `\\` through its `)`), outermost first. The group itself is desugared away, into
    /// `\\project.name \\project.id`.
    pub group_locs: Locs,
}

/// An expression, together with where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    /// Where the whole expression was written, e.g. both operands and the operator of a sum.
    pub loc: Loc,
}

impl Expr {
    pub fn new(kind: ExprKind, loc: Loc) -> Self {
        Expr { kind, loc }
    }
}

impl From<ExprKind> for Expr {
    /// An expression with no location.
    fn from(kind: ExprKind) -> Self {
        Expr::new(kind, Loc::NONE)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Number(String),
    Date(Date),
    /// A date with a time of day, e.g. `@2026-11-22T11:33:00`.
    Timestamp(Timestamp),
    Duration(Duration),
    String(String),
    /// A string with interpolated expressions, written as a flagged string with the `f` flag, e.g.
    /// `^f"Hello {username}!"`. It always has at least one [`FormatStringPart::Expr`]; a flagged
    /// string without one is an [`ExprKind::String`].
    FormatString(Vec<FormatStringPart>),
    Variable(String),
    Path(Vec<PathPart>),
    ConditionSet(ConditionSet),
    /// A condition set scoped to a single related record, written as a path immediately followed —
    /// with no space — by a condition set, e.g. `issue{title:dashboard}`. See [`ScopedConditionSet`].
    ScopedConditionSet(ScopedConditionSet),
    HasQuantity(HasQuantity),
    Case(Case),
    Call(Call),
    Product(Box<Expr>, Box<Expr>),
    Quotient(Box<Expr>, Box<Expr>),
    Sum(Box<Expr>, Box<Expr>),
    Difference(Box<Expr>, Box<Expr>),
    Comparison(Box<Comparison>),
    /// Boolean negation of an expression, written with a `!` prefix, e.g. `!foo:2` or `!is_deleted`.
    /// This binds more loosely than comparison, so `!foo:2` negates the whole comparison.
    Not(Box<Expr>),
    /// A window function application, written as `%%( ... )%func(args)`. The `%%( ... )` defines the
    /// window (partition and ordering), and the trailing `%func` applies a window function over it.
    Window(WindowFn),
    /// An anonymous function applied to arguments, e.g. `value|(@d => @d:<0)`. Anonymous functions
    /// can only be applied immediately, via a pipe, so this node always carries its arguments. Like
    /// a user-defined function, its parameters are bound to the arguments and its body is inlined.
    AnonymousFunctionCall(Box<AnonymousFunctionCall>),
    /// A function given as an argument to a call, e.g. the `@t => @t:=="urgent"` in
    /// `tags|some(@t => @t:=="urgent")`. Only the functions that apply a function to the elements
    /// of an array (`map`, `filter`, `some`, `every`, and `reduce`) accept one. See [`FunctionArg`].
    FunctionArg(Box<FunctionArg>),
    /// A scalar subquery, written as `#( query )`. The inner query must produce a single value, which
    /// is inlined as a parenthesized `(SELECT ...)`. This is what gives a constant defined via
    /// `@name = #( ... )` its value.
    Subquery(Box<Query>),
}

/// A piece of a [format string](ExprKind::FormatString).
#[derive(Debug, Clone, PartialEq)]
pub enum FormatStringPart {
    /// Literal text, with any escape sequences already interpreted. Never empty.
    Text(String),
    /// An interpolated expression, the `username` in `^f"Hello {username}!"`.
    Expr(Expr),
}

impl FormatStringPart {
    /// The interpolated expression, if this is one.
    pub fn expr(&self) -> Option<&Expr> {
        match self {
            FormatStringPart::Expr(expr) => Some(expr),
            FormatStringPart::Text(_) => None,
        }
    }

    /// The interpolated expression, mutably, if this is one.
    pub fn expr_mut(&mut self) -> Option<&mut Expr> {
        match self {
            FormatStringPart::Expr(expr) => Some(expr),
            FormatStringPart::Text(_) => None,
        }
    }
}

/// An anonymous function applied to arguments, written as `value|(@param => body)`. The piped-in
/// value becomes the first argument. There is no way to name or store an anonymous function, so it
/// is always applied at the point where it is written.
#[derive(Debug, Clone, PartialEq)]
pub struct AnonymousFunctionCall {
    /// Parameter names, without the `@` sigil, in order.
    pub params: Vec<String>,
    /// The function body: zero or more local assignments followed by a single result expression.
    pub body: FunctionBody,
    /// The arguments to which the function is applied. The first is the piped-in value; any others
    /// come from parenthesized arguments following the anonymous function.
    pub args: Vec<Expr>,
}

/// A function written as an argument of a call, like an anonymous function without its outer
/// parentheses: `@e @i => body`. Unlike an anonymous function, it isn't applied where it's written:
/// the function that it's given to applies it, e.g. to each element of an array.
#[derive(Debug, Clone, PartialEq)]
pub struct FunctionArg {
    /// Parameter names, without the `@` sigil, in order.
    pub params: Vec<String>,
    /// The function body: zero or more local assignments followed by a single result expression.
    pub body: FunctionBody,
}

/// A window function application: a function applied over a window defined by partition and ordering
/// expressions. Written as `%%( partition\p ordering\s )%func(args)`. Compiles to a SQL window
/// function (`func(args) OVER (PARTITION BY ... ORDER BY ...)`).
#[derive(Debug, Clone, PartialEq)]
pub struct WindowFn {
    /// The window function name as written, e.g. `row_number`, `sum`, `lag`.
    pub function: String,
    /// Where the function was named (e.g. `%row_number`).
    pub function_loc: Loc,
    /// The function's value arguments (e.g. the column for `sum`, or the column plus offset and
    /// default for `lag`). Empty for ranking functions like `row_number`.
    pub args: Vec<Expr>,
    /// The `PARTITION BY` expressions, taken from the window definition's `\p`-flagged entries (and
    /// any entries with no flag).
    pub partition_by: Vec<Expr>,
    /// Where each of the [`partition_by`](Self::partition_by) entries was written, including its
    /// flags (the `account\p` of `%%(account\p date\s)`, where the expression's own location is
    /// just `account`). It has a location for each entry, in the same order, or is empty for a
    /// window that wasn't parsed from source.
    pub partition_by_locs: Locs,
    /// The `ORDER BY` entries, taken from the window definition's `\s`-flagged entries.
    pub order_by: Vec<SortExpr>,
}

impl Expr {
    /// The number zero, with no location.
    pub fn zero() -> Self {
        ExprKind::Number("0".to_string()).into()
    }

    pub fn is_zero(&self) -> bool {
        match &self.kind {
            ExprKind::Number(num) => num == "0",
            _ => false,
        }
    }

    pub fn is_null(&self) -> bool {
        match &self.kind {
            ExprKind::Variable(name) => name == LITERAL_NULL,
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        match &self.kind {
            ExprKind::ConditionSet(condition_set) => condition_set.is_empty(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Date {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

impl Date {
    pub fn to_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// A time of day, as written in a [`Timestamp`] literal. It has no time zone.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TimeOfDay {
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    /// The fraction of a second, in microseconds.
    pub microsecond: u32,
}

impl TimeOfDay {
    /// The time as `HH:MM:SS`, followed by the fraction of a second when there is one, e.g.
    /// `11:33:00` or `11:33:00.25`.
    pub fn to_iso(&self) -> String {
        let mut iso = format!("{:02}:{:02}:{:02}", self.hour, self.minute, self.second);
        if self.microsecond != 0 {
            let fraction = format!("{:06}", self.microsecond);
            iso.push('.');
            iso.push_str(fraction.trim_end_matches('0'));
        }
        iso
    }
}

/// A date and a time of day, without a time zone, e.g. `@2026-11-22T11:33:00`.
#[derive(Debug, Clone, PartialEq)]
pub struct Timestamp {
    pub date: Date,
    pub time: TimeOfDay,
}

impl Timestamp {
    /// The timestamp in ISO 8601 format, with a `T` between the date and the time, e.g.
    /// `2026-11-22T11:33:00`.
    pub fn to_iso(&self) -> String {
        format!("{}T{}", self.date.to_iso(), self.time.to_iso())
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Duration {
    pub years: f64,
    pub months: f64,
    pub weeks: f64,
    pub days: f64,
    pub hours: f64,
    pub minutes: f64,
    pub seconds: f64,
}

impl Duration {
    pub fn to_iso(&self) -> String {
        let mut result = String::new();
        if self.years != 0.0 {
            result.push_str(&format!("{}Y", self.years));
        }
        if self.months != 0.0 {
            result.push_str(&format!("{}M", self.months));
        }
        if self.weeks != 0.0 {
            result.push_str(&format!("{}W", self.weeks));
        }
        if self.days != 0.0 {
            result.push_str(&format!("{}D", self.days));
        }
        if self.hours != 0.0 || self.minutes != 0.0 || self.seconds != 0.0 {
            result.push('T');
            if self.hours != 0.0 {
                result.push_str(&format!("{}H", self.hours));
            }
            if self.minutes != 0.0 {
                result.push_str(&format!("{}M", self.minutes));
            }
            if self.seconds != 0.0 {
                result.push_str(&format!("{}S", self.seconds));
            }
        }
        if result.is_empty() {
            "PT0S".to_string()
        } else {
            result
        }
    }
}

/// One `.`-separated part of a path, together with where it was written.
#[derive(Debug, Clone, PartialEq)]
pub struct PathPart {
    pub kind: PathPartKind,
    /// Where the part was written. For a `#table` part, this covers the table name and any linking
    /// column (`#table(column)`), but not the condition set that may follow, whose entries have
    /// locations of their own.
    pub loc: Loc,
}

impl PathPart {
    pub fn new(kind: PathPartKind, loc: Loc) -> Self {
        PathPart { kind, loc }
    }
}

impl From<PathPartKind> for PathPart {
    /// A path part with no location.
    fn from(kind: PathPartKind) -> Self {
        PathPart::new(kind, Loc::NONE)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PathPartKind {
    Column(String),
    TableWithOne(TableName),
    TableWithMany(TableWithMany),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableWithMany {
    pub table: TableName,
    /// Where the table was named: its `#` and its name, with any schema (`#/sales/orders`), but
    /// without the linking column.
    pub table_loc: Loc,
    pub condition_set: ConditionSet,
    /// Where the condition set was written, from its opening `{` or `[` through its closing one.
    /// [`Loc::NONE`] when there is none.
    pub condition_set_loc: Loc,
    pub linking_column: Option<String>,
    /// Where the linking column was named: just the name within the parentheses (with its
    /// backticks, when it's quoted). [`Loc::NONE`] when there is none.
    pub linking_column_loc: Loc,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Comparison {
    pub left: ComparisonSide,
    pub operator: Operator,
    pub right: ComparisonSide,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ComparisonSide {
    Expr(Expr),
    Expansion(ConditionSet),
    Range(Range),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Range {
    pub lower: RangeBound,
    pub upper: RangeBound,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RangeBound {
    pub expr: Expr,
    pub exclusivity: Exclusivity,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Exclusivity {
    Inclusive,
    Exclusive,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Operator {
    /// Case-sensitive exact equality (`:==`). Also used internally wherever a strict equality
    /// comparison is synthesized (e.g. null checks, zero comparisons, case-variant conditions).
    Eq,
    /// Case-insensitive equality (`:=`). Behaves like [`Operator::Eq`] except that, when the
    /// left-hand side is known to be text, it compares case-insensitively (mirroring the
    /// normalization the match operator `:` applies). Falls back to strict equality otherwise.
    EqCi,
    Gt,
    Gte,
    Lt,
    Lte,
    Like,
    /// Regular-expression match (`:~`), optionally with flags (e.g. `:\c~`).
    RegexMatch(RegexFlags),
    /// The general-purpose "match" operator (`:`). Behaves like [`Operator::Eq`] except that it
    /// applies type-aware matching (e.g. case-insensitive "contains" for text values).
    Match,
}

/// The flags of a regular-expression match, written between the `:` and `~` of the operator after a
/// backslash, e.g. `:\cm~`. They mirror Python's inline flags of the same letters, except that
/// matching is case-insensitive unless `c` is given. With no flags, `.` doesn't match a newline,
/// and `^` and `$` match only at the start and end of the whole text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RegexFlags {
    /// `c`: match case-sensitively.
    pub case_sensitive: bool,
    /// `m`: `^` and `$` also match at the start and end of each line.
    pub multiline: bool,
    /// `s`: `.` also matches a newline.
    pub dot_all: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ConditionSet {
    pub conjunction: Conjunction,
    pub entries: Vec<Expr>,
}

impl ConditionSet {
    pub fn is_empty(&self) -> bool {
        self.entries.iter().all(|entry| entry.is_empty())
    }

    pub fn via_and(entries: Vec<Expr>) -> Self {
        ConditionSet {
            conjunction: Conjunction::And,
            entries,
        }
    }

    pub fn via_or(entries: Vec<Expr>) -> Self {
        ConditionSet {
            conjunction: Conjunction::Or,
            entries,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Conjunction {
    #[default]
    And,
    Or,
}

/// A condition set scoped to a single related record, written as a path immediately followed by a
/// condition set with no space between them, e.g. `issue{title:dashboard}` or
/// `issue[title:dashboard description:dashboard]`.
///
/// Every entry of the `condition_set` is evaluated as though `path` had been written in front of it,
/// so `issue{title:dashboard}` scopes `title:dashboard` to the base record's issue (the same as
/// `issue.title:dashboard`). Unlike prefixing the path syntactically, this scopes the _whole_
/// condition set — including entries that have no leading column reference to prefix, most notably a
/// bare [default text search](ExprKind::String) term. That is why the scoping is resolved in the
/// compiler (against the related table) rather than desugared away in the parser: `issue{dashboard}`
/// searches the issue's text columns, which has no flat-syntax equivalent.
#[derive(Debug, Clone, PartialEq)]
pub struct ScopedConditionSet {
    /// The path to the single related record the condition set is scoped to.
    pub path: Vec<PathPart>,
    pub condition_set: ConditionSet,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HasQuantity {
    pub quantity: Quantity,
    pub path_parts: Vec<PathPart>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Quantity {
    AtLeastOne,
    Zero,
}

/// A case expression, e.g. `? a:1 ~ "one" a:2 ~ "two" ~~ "other"`. Each [`CaseVariant`] pairs a
/// condition with a value; the `fallback` supplies the value used when no condition matches. This
/// compiles to a SQL searched `CASE` expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    pub variants: Vec<CaseVariant>,
    pub fallback: Box<Expr>,
}

/// One `condition ~ value` arm of a [`Case`] expression.
#[derive(Debug, Clone, PartialEq)]
pub struct CaseVariant {
    pub condition: Expr,
    pub value: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub name: String,
    /// Where the function was named (e.g. `|upper`, `%count`, or `@@max`).
    pub name_loc: Loc,
    pub dimension: FunctionDimension,
    /// The arguments. For a piped call, the piped-in value comes first, followed by those in
    /// parentheses. For an aggregate function, that's the aggregated value, followed by the value
    /// arguments in its parentheses (e.g. the `0.5` of `x%percentile(0.5)`); a standalone aggregate
    /// like `%count` has none.
    pub args: Vec<Expr>,
    pub syntax: CallSyntax,
    /// The sorting entries written within an aggregate function's parentheses, e.g. the `\\name`
    /// in `#labels.name%list(\\name)`. Always empty for scalar functions.
    pub order_by: Vec<AggregateSortExpr>,
}

/// One sorting entry within an aggregate function's parentheses. Either a `\\`-prefixed sorting
/// expression (`%list(\\created_at%min \d)`) or the column flags `\s`, `\sd`, etc., which sort by
/// the value being aggregated (`%list(\sd)`).
#[derive(Debug, Clone, PartialEq)]
pub struct AggregateSortExpr {
    pub key: AggregateSortKey,
    pub direction: SortDirection,
    pub nulls_sort: NullsSort,
    /// Where the whole entry was written, including its flags.
    pub loc: Loc,
}

/// What an [`AggregateSortExpr`] sorts by.
#[derive(Debug, Clone, PartialEq)]
pub enum AggregateSortKey {
    /// The value being aggregated, written via the `\s` column flag (e.g. `%list(\s)`).
    Value,
    /// An arbitrary expression, written with the `\\` prefix (e.g. `%list(\\created_at%min)`).
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallSyntax {
    Standalone,
    Piped,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FunctionDimension {
    Scalar,
    Aggregate,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResultColumnStatement {
    Spec(ColumnSpec),
    Glob(ColumnGlob),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColumnSpec {
    pub expr: Expr,
    pub alias: Option<String>,
    pub column_control: ColumnControl,
    /// Optional column-level annotation, written last in the spec as `@{ ... }`. When present, this
    /// is always a [`AnnotationValue::Object`].
    pub annotation: Option<AnnotationValue>,
    /// Where the annotation was written: the whole of it, from its `@` through its closing `}`.
    /// [`Loc::NONE`] when there is none.
    pub annotation_loc: Loc,
    /// Where the whole spec was written, through its alias, flags, and annotation. For a result
    /// column statement (`$title -> name \s`), this begins at its `$` — also when the statement is
    /// written within a nesting group. For an adjustment within a glob's parentheses (the `id \h`
    /// of `$*(id \h)`), it's just the adjustment.
    pub loc: Loc,
    /// For a statement written within a nesting group, like the `$name` of `$author.( $name )`:
    /// where each enclosing group was written (the whole of it, from its `$` through its `)`),
    /// outermost first. The group itself is desugared away, into `$author.name`.
    pub group_locs: Locs,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ColumnControl {
    pub sort: Option<SortSpec>,
    pub group: Option<GroupSpec>,
    pub is_partition_by: bool,
    pub is_hidden: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct GroupSpec {
    /// A GroupSpec without an ordinal means that we'd like to group by the column, but we want to
    /// infer the ordinality from the ColumnSpec's position within the ColumnLayout.
    pub ordinal: Option<u32>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct SortSpec {
    /// A SortSpec without an ordinal means that we'd like to sort by the column, but we want to
    /// infer the ordinality from the ColumnSpec's position within the ColumnLayout.
    pub ordinal: Option<u32>,
    pub direction: SortDirection,
    pub nulls_sort: NullsSort,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub enum NullsSort {
    First,
    #[default]
    Last,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ColumnGlob {
    pub head: Vec<PathPart>,
    pub specs: Vec<ColumnSpec>,
    /// Where the glob was written, from its head through the `*` (excluding the specs that may
    /// follow, which have locations of their own).
    pub loc: Loc,
    /// Where the whole statement was written, from its `$` through the `)` that closes its specs
    /// (or through the `*`, when it has none).
    pub statement_loc: Loc,
    /// Where the specs were written, from their opening `(` through their closing `)`.
    /// [`Loc::NONE`] when there are none.
    pub specs_loc: Loc,
    /// As for a [`ColumnSpec`]: where each enclosing nesting group was written, outermost first.
    pub group_locs: Locs,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(entries: Vec<(&str, AnnotationValue)>) -> AnnotationValue {
        AnnotationValue::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        )
    }

    #[test]
    fn test_meta_value_serialization() {
        // Numbers are unquoted, booleans are real JSON booleans, null is null, and object key order
        // is preserved.
        let value = AnnotationValue::Array(vec![
            obj(vec![("width", AnnotationValue::Number("100".to_string()))]),
            obj(vec![
                (
                    "formatter",
                    AnnotationValue::String("timeElapsed".to_string()),
                ),
                ("textColor", AnnotationValue::String("light".to_string())),
            ]),
            obj(vec![
                ("format", AnnotationValue::String("YYYY-MM-DD".to_string())),
                ("datePicker", AnnotationValue::Bool(true)),
            ]),
            obj(vec![("missing", AnnotationValue::Null)]),
        ]);
        let json = serde_json::to_string(&value).unwrap();
        assert_eq!(
            json,
            r#"[{"width":100},{"formatter":"timeElapsed","textColor":"light"},{"format":"YYYY-MM-DD","datePicker":true},{"missing":null}]"#
        );
    }

    #[test]
    fn test_annotation_value_deserialization() {
        // The reverse of serialization: the entries of an object stay in order, and a number is
        // written plainly.
        let json =
            r#"{"width":100,"ratio":-2.5,"big":1e3,"tags":["a",true,null],"nested":{"b":1,"a":2}}"#;
        let value: AnnotationValue = serde_json::from_str(json).unwrap();
        assert_eq!(
            value,
            obj(vec![
                ("width", AnnotationValue::Number("100".to_string())),
                ("ratio", AnnotationValue::Number("-2.5".to_string())),
                ("big", AnnotationValue::Number("1000".to_string())),
                (
                    "tags",
                    AnnotationValue::Array(vec![
                        AnnotationValue::String("a".to_string()),
                        AnnotationValue::Bool(true),
                        AnnotationValue::Null,
                    ])
                ),
                (
                    "nested",
                    obj(vec![
                        ("b", AnnotationValue::Number("1".to_string())),
                        ("a", AnnotationValue::Number("2".to_string())),
                    ])
                ),
            ])
        );
        assert_eq!(
            serde_json::to_string(&value).unwrap(),
            r#"{"width":100,"ratio":-2.5,"big":1000,"tags":["a",true,null],"nested":{"b":1,"a":2}}"#
        );
    }

    #[test]
    fn test_meta_value_float_serialization() {
        let value = AnnotationValue::Number("-2.5".to_string());
        assert_eq!(serde_json::to_string(&value).unwrap(), "-2.5");
    }
}
