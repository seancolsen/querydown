//! Removing what code refers to: see [`Modification::Remove`].
//!
//! The trace of the code says where each thing that's removed is referred to. Each reference is
//! inside one or more *entries* of the code: the parts of it that can be taken out and leave code
//! that still makes sense (a condition, a result column, a sorting entry, a definition, …; see
//! [`Entries`]). The innermost entry that holds a reference is taken out. That may leave a list of
//! entries empty, which then goes too (the braces of a `#table{…}` filter, an emptied `{…}` set as
//! an entry of its own), or can't (the result columns of a query, which without any would show
//! every column). A definition that's taken out is removed too: what refers to it goes as well, and
//! so on, until nothing more has to go.
//!
//! Then the code is compiled in the world as it is after the removal (the database without what's
//! removed, and the prelude with the same removal made to it). Where it doesn't compile, because of
//! something that no reference showed (a later stage of a pipeline using a column of the stage
//! before that's gone, say), the entry where the error is goes too, and the code is compiled again.

use std::collections::{HashMap, HashSet};

use querydown_parser::ast::{
    AggregateSortKey, ComparisonSide, ConditionSet, Definitions, Expr, ExprKind, FormatStringPart,
    FunctionBody, Loc, Locs, PathPart, PathPartKind, Query, ResultColumnStatement, SortExpr,
    Transformation,
};
use querydown_parser::error::Section;

use crate::compiler::trace::{DefinitionId, RefTarget, Reference, SourceSpan, Trace};
use crate::schema::{edit::SchemaEdit, ColumnId, TableId};
use crate::Error;

use super::edits::EditSet;
use super::rename::skip_padding;
use super::workspace::{Applied, BaseTable, Parsed, Subject, Workspace, World};
use super::{msg, Modification, Target};

/// How many times at most the code is compiled again after an entry is taken out where it didn't
/// compile.
const MAX_ROUNDS: usize = 8;

/// Removes from the code of `ws` what refers to what `target` names. `modification` is the whole
/// modification, which is made to the prelude too.
pub(super) fn remove<'a>(
    ws: &Workspace<'a>,
    modification: &Modification,
    target: &Target,
) -> Result<Applied<'a>, Error> {
    if matches!(target, Target::Schema { schema } if schema.is_empty()) {
        return Err(msg::current_schema_not_removable());
    }
    let Some(subject) = ws.subject(target) else {
        return Ok(ws.unchanged());
    };
    let gone = Gone::of(ws, &subject);
    // A section of a query has no base table in its code to take out.
    if let Some(BaseTable::Real(id)) = ws.base_table() {
        if gone.tables.contains(&id) {
            return Err(msg::base_table_removed(&ws.describe(RefTarget::Table(id))));
        }
    }
    let world = ws.world_after(modification, schema_edit(ws, &subject))?;
    let mut removal = Removal::new(ws, &world, gone);
    if let Subject::Definition(index) = subject {
        // The definitions of the code that this one replaces go with it, so that they don't take
        // its place.
        let mut removed = ws.replaced_by(index);
        removed.push(index);
        for index in removed {
            let id = ws.definitions[index].id;
            removal.gone.definitions.insert(id);
            if let Some(&node) = removal.entries.by_definition.get(&id) {
                removal.mark(
                    node,
                    Cause::new(SourceSpan::of(ws.definitions[index].name_loc)),
                )?;
            }
        }
    }
    removal.propagate()?;
    if let Some(BaseTable::Defined(index)) = ws.base_table() {
        let id = ws.definitions[index].id;
        if removal.gone.definitions.contains(&id) {
            return Err(msg::base_table_removed(
                &ws.describe(RefTarget::Definition(id)),
            ));
        }
    }

    for _ in 0..MAX_ROUNDS {
        let edits = removal.edits();
        let retraced = ws.retrace(&world, &edits)?;
        match retraced.trace {
            Ok(after) => {
                if !removal.check(&after, &edits)? {
                    return Ok(Applied { edits });
                }
            }
            Err(error) => removal.repair(error, &edits)?,
        }
        removal.propagate()?;
    }
    Err(msg::removal_unsettled())
}

/// The change that removing `subject` is to the database, if it's one.
fn schema_edit<'a>(ws: &Workspace<'a>, subject: &Subject) -> Option<SchemaEdit<'a>> {
    let schema = ws.schema();
    match subject {
        Subject::Schema(path) => {
            // The names of the schema as the database spells them, which the target needn't.
            let table = schema
                .tables
                .values()
                .find(|table| table.schema.starts_with(path))?;
            Some(SchemaEdit::RemoveSchema {
                schema: &table.schema[..path.len()],
            })
        }
        Subject::Table(id) => {
            let table = &schema.tables[id];
            Some(SchemaEdit::RemoveTable {
                schema: &table.schema,
                table: &table.name,
            })
        }
        Subject::Column(table_id, column_id) => {
            let table = &schema.tables[table_id];
            let column = table.columns.get(column_id)?;
            Some(SchemaEdit::RemoveColumn {
                schema: &table.schema,
                table: &table.name,
                column: &column.name,
            })
        }
        Subject::Definition(_) => None,
    }
}

/// What's removed, in terms of what the code's trace refers to.
#[derive(Debug, Default)]
struct Gone {
    tables: HashSet<TableId>,
    column: Option<(TableId, ColumnId)>,
    /// The definitions that are removed: the one removed, if it's a definition, and those that go
    /// because they refer to what's removed. A definition of the prelude that the code can't use
    /// any more counts as removed, even if the prelude keeps it.
    definitions: HashSet<DefinitionId>,
}

impl Gone {
    fn of(ws: &Workspace, subject: &Subject) -> Self {
        let mut gone = Gone::default();
        match subject {
            Subject::Schema(path) => {
                let tables = ws.schema().tables.values();
                gone.tables = tables
                    .filter(|table| table.schema.starts_with(path))
                    .map(|table| table.id)
                    .collect();
            }
            Subject::Table(id) => {
                gone.tables.insert(*id);
            }
            Subject::Column(table, column) => gone.column = Some((*table, *column)),
            Subject::Definition(index) => {
                gone.definitions.insert(ws.definitions[*index].id);
            }
        }
        gone
    }

    /// Whether `target` is gone: a table that's removed (or a column of one), the column that's
    /// removed, or a definition that's removed.
    fn has(&self, target: RefTarget) -> bool {
        match target {
            RefTarget::Table(table) => self.tables.contains(&table),
            RefTarget::Column(table, column) => {
                self.tables.contains(&table) || self.column == Some((table, column))
            }
            RefTarget::Definition(id) => self.definitions.contains(&id),
        }
    }
}

// -------------------------------------------------------------------------------------------------
// Entries
// -------------------------------------------------------------------------------------------------

type NodeId = usize;
type ListId = usize;

/// A part of the code that can be taken out: an entry of a list (a condition, a result column, …),
/// or the brackets around a list that's emptied.
#[derive(Debug)]
struct Node {
    span: SourceSpan,
    /// The list that it's an entry of. `None` for brackets.
    list: Option<ListId>,
    /// Whether it's taken out exactly, rather than with the whitespace that sets it apart.
    exact: bool,
    /// The definition that it is, if it's one.
    definition: Option<DefinitionId>,
}

/// What happens when every entry of a list is taken out.
#[derive(Debug, Clone, Copy)]
enum Emptied {
    /// Nothing more: the list may be empty (the conditions of a query, its definitions, …).
    Stays,
    /// The entry that holds the list goes (that of a `{…}` set, a nesting group, an expansion).
    Escalates { container: SourceSpan },
    /// The brackets around the list go (`#comments{…}`, the adjustments of a glob).
    Brackets(NodeId),
    /// The result columns of a query. A query without any would show every column, so the entry
    /// that holds a subquery goes, and otherwise nothing can be done. `anchor` is the query's
    /// base table, which only an entry that holds the query can hold.
    LastColumn { anchor: Option<SourceSpan> },
}

#[derive(Debug)]
struct List {
    /// In the order they're written.
    members: Vec<NodeId>,
    emptied: Emptied,
    /// Whether the entries are separated by commas (`a:1, b:2`) rather than by whitespace.
    commas: bool,
}

/// What kind of list a list with a key is, to tell apart lists held by the same code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ListKind {
    Group,
    Set,
    Scoped,
    ExpansionLeft,
    ExpansionRight,
    Filter,
    Adjustments,
    AggregateSorting,
    Window,
}

/// The entries of a piece of code: everything that can be taken out of it, found by walking its
/// syntax tree.
///
/// The entries of a nesting group are written within it, and its head (the `author` of
/// `$author.( $name $email )`) is outside of all of them, so the group is an entry of its own,
/// which holds the list of its entries. Its head is copied into each of its entries' syntax trees,
/// so what's in it is found once for each: entries and lists are told apart by where they're
/// written, and found once.
#[derive(Debug, Default)]
struct Entries<'s> {
    source: &'s str,
    nodes: Vec<Node>,
    lists: Vec<List>,
    node_at: HashMap<(SourceSpan, bool), NodeId>,
    list_at: HashMap<(SourceSpan, ListKind), ListId>,
    by_definition: HashMap<DefinitionId, NodeId>,
    /// Where each glob is written, from its head through its `*` ([`ColumnGlob::loc`]).
    ///
    /// [`ColumnGlob::loc`]: querydown_parser::ast::ColumnGlob::loc
    globs: HashSet<SourceSpan>,
    /// Where each base table is named.
    base_tables: HashSet<SourceSpan>,
}

impl<'s> Entries<'s> {
    fn of(parsed: &Parsed, source: &'s str) -> Self {
        let mut entries = Entries {
            source,
            ..Entries::default()
        };
        match parsed {
            Parsed::Query(query) => entries.query(query),
            Parsed::Definitions(definitions) => entries.definitions(definitions),
            Parsed::Section(section) => {
                let stage = Transformation {
                    conditions: section.conditions.clone(),
                    sorting: section.sorting.clone(),
                    result_columns: section.display.clone(),
                };
                entries.stage(&stage, None);
            }
        }
        entries
    }

    fn list(&mut self, key: Option<(SourceSpan, ListKind)>, emptied: Emptied) -> ListId {
        if let Some(list) = key.and_then(|key| self.list_at.get(&key)) {
            return *list;
        }
        let list = self.lists.len();
        self.lists.push(List {
            members: vec![],
            emptied,
            commas: false,
        });
        if let Some(key) = key {
            self.list_at.insert(key, list);
        }
        list
    }

    fn node(&mut self, span: SourceSpan, list: Option<ListId>, exact: bool) -> NodeId {
        if let Some(node) = self.node_at.get(&(span, exact)) {
            return *node;
        }
        let node = self.nodes.len();
        self.nodes.push(Node {
            span,
            list,
            exact,
            definition: None,
        });
        self.node_at.insert((span, exact), node);
        if let Some(list) = list {
            self.lists[list].members.push(node);
        }
        node
    }

    /// The entry written at `loc` of `list`, if it's located.
    fn entry(&mut self, loc: Loc, list: ListId) -> Option<NodeId> {
        SourceSpan::of(loc).map(|span| self.node(span, Some(list), false))
    }

    /// The brackets written at `loc`, which go when the list within them is emptied.
    fn brackets(&mut self, loc: Loc, kind: ListKind) -> Option<ListId> {
        let span = SourceSpan::of(loc)?;
        let brackets = self.node(span, None, true);
        Some(self.list(Some((span, kind)), Emptied::Brackets(brackets)))
    }

    /// Whether the first two of `entries` are separated by a comma.
    fn separated_by_commas(&self, entries: &[Expr]) -> bool {
        let (Some(first), Some(second)) = (
            entries.first().and_then(|e| SourceSpan::of(e.loc)),
            entries.get(1).and_then(|e| SourceSpan::of(e.loc)),
        ) else {
            return false;
        };
        let Some(between) = self.source.get(first.end..second.start) else {
            return false;
        };
        between[skip_padding(between, 0)..].starts_with(',')
    }

    /// The entries of a condition set (or an expansion), each in `list`.
    fn condition_entries(&mut self, entries: &[Expr], list: ListId) {
        if self.separated_by_commas(entries) {
            self.lists[list].commas = true;
        }
        for entry in entries {
            self.entry(entry.loc, list);
            self.expr(entry);
        }
    }

    /// The list of the entries of the innermost of `group_locs` (the nesting groups that an entry
    /// is written within, outermost first), each group being an entry of the one around it, and the
    /// outermost one of `list`.
    fn grouped(&mut self, mut list: ListId, group_locs: &Locs) -> ListId {
        for loc in group_locs.iter() {
            let Some(span) = SourceSpan::of(*loc) else {
                continue;
            };
            self.node(span, Some(list), false);
            list = self.list(
                Some((span, ListKind::Group)),
                Emptied::Escalates { container: span },
            );
        }
        list
    }

    fn definitions(&mut self, definitions: &Definitions) {
        let list = self.list(None, Emptied::Stays);
        let add = |entries: &mut Self, loc: Loc, id: DefinitionId| {
            if let Some(node) = entries.entry(loc, list) {
                entries.nodes[node].definition = Some(id);
                entries.by_definition.insert(id, node);
            }
        };
        for def in &definitions.constants {
            add(self, def.loc, DefinitionId::constant(def));
            self.expr(&def.expr);
        }
        for def in &definitions.functions {
            add(self, def.loc, DefinitionId::function(def));
            self.body(&def.body);
        }
        for def in &definitions.custom_comparisons {
            add(self, def.loc, DefinitionId::custom_comparison(def));
            self.expr(&def.body);
        }
        for def in &definitions.computed_columns {
            add(self, def.loc, DefinitionId::computed_column(def));
            self.expr(&def.expr);
        }
        for def in &definitions.tables {
            add(self, def.loc, DefinitionId::table_definition(def));
            self.query(&def.query);
        }
    }

    fn query(&mut self, query: &Query) {
        self.definitions(&query.definitions);
        let anchor = SourceSpan::of(query.base_table_loc);
        self.base_tables.extend(anchor);
        for stage in &query.transformations {
            self.stage(stage, anchor);
        }
        for member in &query.unions {
            let anchor = SourceSpan::of(member.base_table_loc);
            self.base_tables.extend(anchor);
            self.stage(&member.transformation, anchor);
        }
    }

    /// A stage of a query (or a query of a union) whose base table is written at `anchor`.
    fn stage(&mut self, stage: &Transformation, anchor: Option<SourceSpan>) {
        let conditions = self.list(None, Emptied::Stays);
        self.condition_entries(&stage.conditions.entries, conditions);
        let sorting = self.list(None, Emptied::Stays);
        for sort in &stage.sorting {
            let list = self.grouped(sorting, &sort.group_locs);
            self.entry(sort.loc, list);
            self.expr(&sort.expr);
        }
        if stage.result_columns.is_empty() {
            return;
        }
        let columns = self.list(None, Emptied::LastColumn { anchor });
        for statement in &stage.result_columns {
            match statement {
                ResultColumnStatement::Spec(spec) => {
                    let list = self.grouped(columns, &spec.group_locs);
                    self.entry(spec.loc, list);
                    self.expr(&spec.expr);
                }
                ResultColumnStatement::Glob(glob) => {
                    let list = self.grouped(columns, &glob.group_locs);
                    self.entry(glob.statement_loc, list);
                    self.globs.extend(SourceSpan::of(glob.loc));
                    self.path(&glob.head);
                    if glob.specs.is_empty() {
                        continue;
                    }
                    let adjustments = self.brackets(glob.specs_loc, ListKind::Adjustments);
                    for spec in &glob.specs {
                        if let Some(list) = adjustments {
                            self.entry(spec.loc, list);
                        }
                        self.expr(&spec.expr);
                    }
                }
            }
        }
    }

    fn body(&mut self, body: &FunctionBody) {
        for assignment in &body.assignments {
            self.expr(&assignment.expr);
        }
        self.expr(&body.expr);
    }

    fn path(&mut self, parts: &[PathPart]) {
        for part in parts {
            let PathPartKind::TableWithMany(many) = &part.kind else {
                continue;
            };
            let entries = &many.condition_set.entries;
            if entries.is_empty() {
                continue;
            }
            match self.brackets(many.condition_set_loc, ListKind::Filter) {
                Some(list) => self.condition_entries(entries, list),
                None => entries.iter().for_each(|entry| self.expr(entry)),
            }
        }
    }

    /// The entries of `set`, written at `loc`, which go with the entry that holds them.
    fn set(&mut self, set: &ConditionSet, loc: Loc, kind: ListKind) {
        match SourceSpan::of(loc) {
            Some(container) => {
                let list = self.list(Some((container, kind)), Emptied::Escalates { container });
                self.condition_entries(&set.entries, list);
            }
            None => set.entries.iter().for_each(|entry| self.expr(entry)),
        }
    }

    fn side(&mut self, side: &ComparisonSide, loc: Loc, kind: ListKind) {
        match side {
            ComparisonSide::Expr(expr) => self.expr(expr),
            ComparisonSide::Expansion(set) => self.set(set, loc, kind),
            ComparisonSide::Range(range) => {
                self.expr(&range.lower.expr);
                self.expr(&range.upper.expr);
            }
        }
    }

    fn sort_entries(&mut self, sorting: &[SortExpr], list: ListId) {
        for sort in sorting {
            self.entry(sort.loc, list);
            self.expr(&sort.expr);
        }
    }

    fn expr(&mut self, expr: &Expr) {
        let key = |kind| SourceSpan::of(expr.loc).map(|span| (span, kind));
        match &expr.kind {
            ExprKind::Path(parts) => self.path(parts),
            ExprKind::ConditionSet(set) => self.set(set, expr.loc, ListKind::Set),
            ExprKind::ScopedConditionSet(scoped) => {
                self.path(&scoped.path);
                self.set(&scoped.condition_set, expr.loc, ListKind::Scoped);
            }
            ExprKind::HasQuantity(has) => self.path(&has.path_parts),
            ExprKind::Case(case) => {
                for variant in &case.variants {
                    self.expr(&variant.condition);
                    self.expr(&variant.value);
                }
                self.expr(&case.fallback);
            }
            ExprKind::Call(call) => {
                call.args.iter().for_each(|arg| self.expr(arg));
                if !call.order_by.is_empty() {
                    let list = self.list(key(ListKind::AggregateSorting), Emptied::Stays);
                    for sort in &call.order_by {
                        self.entry(sort.loc, list);
                        if let AggregateSortKey::Expr(key) = &sort.key {
                            self.expr(key);
                        }
                    }
                }
            }
            ExprKind::Product(a, b)
            | ExprKind::Quotient(a, b)
            | ExprKind::Sum(a, b)
            | ExprKind::Difference(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Comparison(comparison) => {
                self.side(&comparison.left, expr.loc, ListKind::ExpansionLeft);
                self.side(&comparison.right, expr.loc, ListKind::ExpansionRight);
            }
            ExprKind::Not(inner) => self.expr(inner),
            ExprKind::Window(window) => {
                window.args.iter().for_each(|arg| self.expr(arg));
                let list = self.list(key(ListKind::Window), Emptied::Stays);
                let located = window.partition_by_locs.len() == window.partition_by.len();
                for (index, partition) in window.partition_by.iter().enumerate() {
                    if located {
                        self.entry(window.partition_by_locs[index], list);
                    }
                    self.expr(partition);
                }
                self.sort_entries(&window.order_by, list);
            }
            ExprKind::AnonymousFunctionCall(call) => {
                call.args.iter().for_each(|arg| self.expr(arg));
                self.body(&call.body);
            }
            ExprKind::FunctionArg(function) => self.body(&function.body),
            ExprKind::Subquery(query) => self.query(query),
            ExprKind::FormatString(parts) => parts
                .iter()
                .filter_map(FormatStringPart::expr)
                .for_each(|part| self.expr(part)),
            ExprKind::Number(_)
            | ExprKind::Date(_)
            | ExprKind::Timestamp(_)
            | ExprKind::Duration(_)
            | ExprKind::String(_)
            | ExprKind::Variable(_) => {}
        }
    }

    /// The innermost entry (of a list) that holds `span`.
    fn innermost(&self, span: SourceSpan) -> Option<NodeId> {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.list.is_some() && contains(node.span, span))
            .min_by_key(|(_, node)| node.span.end - node.span.start)
            .map(|(id, _)| id)
    }
}

/// Whether `outer` holds `inner`.
fn contains(outer: SourceSpan, inner: SourceSpan) -> bool {
    outer.section == inner.section && outer.start <= inner.start && inner.end <= outer.end
}

// -------------------------------------------------------------------------------------------------
// The removal
// -------------------------------------------------------------------------------------------------

/// Why an entry is taken out: the code that refers to something removed (or that doesn't compile
/// without it), and what it refers to, when that's known.
#[derive(Debug, Clone, Copy)]
struct Cause {
    span: Option<SourceSpan>,
    target: Option<RefTarget>,
}

impl Cause {
    fn new(span: Option<SourceSpan>) -> Self {
        Cause { span, target: None }
    }
}

struct Removal<'w, 'a> {
    ws: &'w Workspace<'a>,
    world: &'w World<'a>,
    entries: Entries<'a>,
    gone: Gone,
    marked: Vec<bool>,
    /// The definitions at the top of the prelude, by where each is written.
    prelude_definitions: Vec<(SourceSpan, DefinitionId)>,
}

impl<'w, 'a> Removal<'w, 'a> {
    fn new(ws: &'w Workspace<'a>, world: &'w World<'a>, mut gone: Gone) -> Self {
        let entries = Entries::of(&ws.parsed, ws.code.text());
        let marked = vec![false; entries.nodes.len()];
        let mut prelude_definitions = Vec::new();
        let prelude = &ws.prelude;
        let mut add = |loc: Loc, id: DefinitionId| {
            if let Some(span) = SourceSpan::of(loc) {
                prelude_definitions.push((span, id));
            }
        };
        prelude
            .constants
            .iter()
            .for_each(|def| add(def.loc, DefinitionId::constant(def)));
        prelude
            .functions
            .iter()
            .for_each(|def| add(def.loc, DefinitionId::function(def)));
        prelude
            .custom_comparisons
            .iter()
            .for_each(|def| add(def.loc, DefinitionId::custom_comparison(def)));
        prelude
            .computed_columns
            .iter()
            .for_each(|def| add(def.loc, DefinitionId::computed_column(def)));
        prelude
            .tables
            .iter()
            .for_each(|def| add(def.loc, DefinitionId::table_definition(def)));
        // What the same removal takes out of the prelude is gone.
        for (span, id) in &prelude_definitions {
            if world.prelude_edits.removes(*span) {
                gone.definitions.insert(*id);
            }
        }
        Removal {
            ws,
            world,
            entries,
            gone,
            marked,
            prelude_definitions,
        }
    }

    /// Whether `span` is a part of the code (and not of the prelude).
    fn in_code(&self, span: SourceSpan) -> bool {
        self.ws.edits().holds(span)
    }

    /// The text of the code at `span`.
    fn text(&self, span: Option<SourceSpan>) -> &'a str {
        span.and_then(|span| self.ws.text_at(span)).unwrap_or("")
    }

    fn describe(&self, target: Option<RefTarget>) -> String {
        match target {
            Some(target) => self.ws.describe(target),
            None => "what's removed".to_string(),
        }
    }

    /// Whether `node` is taken out, by itself or along with an entry that holds it.
    fn is_gone(&self, node: NodeId) -> bool {
        let span = self.entries.nodes[node].span;
        self.marked.iter().enumerate().any(|(other, marked)| {
            *marked && (other == node || contains(self.entries.nodes[other].span, span))
        })
    }

    /// Takes out the entry `node`, and whatever has to go with it.
    fn mark(&mut self, node: NodeId, cause: Cause) -> Result<(), Error> {
        if self.marked[node] {
            return Ok(());
        }
        self.marked[node] = true;
        if let Some(id) = self.entries.nodes[node].definition {
            self.gone.definitions.insert(id);
        }
        let Some(list) = self.entries.nodes[node].list else {
            return Ok(());
        };
        let list = &self.entries.lists[list];
        if !list.members.iter().all(|member| self.marked[*member]) {
            return Ok(());
        }
        let emptied = list.emptied;
        match emptied {
            Emptied::Stays => Ok(()),
            Emptied::Brackets(brackets) => self.mark(brackets, cause),
            Emptied::Escalates { container } => match self.entries.innermost(container) {
                Some(holder) => self.mark(holder, cause),
                None => Err(self.not_removable(cause)),
            },
            Emptied::LastColumn { anchor } => {
                match anchor.and_then(|anchor| self.entries.innermost(anchor)) {
                    Some(holder) => self.mark(holder, cause),
                    None => {
                        let what = self.describe(cause.target);
                        let column = self.text(Some(self.entries.nodes[node].span));
                        let error = msg::last_column_removed(&what, column);
                        Err(self.ws.located(error, cause.span))
                    }
                }
            }
        }
    }

    fn not_removable(&self, cause: Cause) -> Error {
        let what = self.describe(cause.target);
        let error = match cause.span {
            Some(span) if self.entries.base_tables.contains(&span) => {
                msg::base_table_removed(&what)
            }
            span => msg::not_removable(&what, self.text(span)),
        };
        self.ws.located(error, cause.span)
    }

    /// Whether a reference to something that's gone doesn't need the code to change: what the
    /// compiler finds for itself, without a name written there, does without it. That's a
    /// definition it looks for (a computed column that a glob lists in place of a column, the
    /// custom comparisons that configure a search or the comparison of a linked record), and what
    /// a glob lists (which lists what's there).
    fn needs_no_change(&self, reference: &Reference) -> bool {
        reference.implicit
            && (matches!(reference.target, RefTarget::Definition(_))
                || reference
                    .span()
                    .is_some_and(|span| self.entries.globs.contains(&span)))
    }

    /// The definition at the top of the prelude that `span` is within.
    fn prelude_definition_at(&self, span: SourceSpan) -> Option<DefinitionId> {
        self.prelude_definitions
            .iter()
            .find(|(at, _)| contains(*at, span))
            .map(|(_, id)| *id)
    }

    /// Takes out what refers to anything that's gone, until nothing more has to go.
    fn propagate(&mut self) -> Result<(), Error> {
        let ws = self.ws;
        loop {
            let known = self.gone.definitions.len();
            for reference in &ws.trace.references {
                if !self.gone.has(reference.target) || self.needs_no_change(reference) {
                    continue;
                }
                let Some(span) = reference.span() else {
                    continue;
                };
                let cause = Cause {
                    span: Some(span),
                    target: Some(reference.target),
                };
                if span.section == Some(Section::Prelude) {
                    // A definition of the prelude that the same removal doesn't change there,
                    // but which refers to what's gone (as a constant or a function of the
                    // prelude does to a column, which the prelude on its own can't tell), can't
                    // be used.
                    if !self.world.prelude_edits.touches(span) {
                        if let Some(id) = self.prelude_definition_at(span) {
                            self.gone.definitions.insert(id);
                        }
                    }
                    continue;
                }
                if !self.in_code(span) {
                    continue;
                }
                match self.entries.innermost(span) {
                    Some(node) => self.mark(node, cause)?,
                    None => return Err(self.not_removable(cause)),
                }
            }
            if self.gone.definitions.len() == known {
                return Ok(());
            }
        }
    }

    /// The edits that take out what's marked.
    fn edits(&self) -> EditSet<'a> {
        let mut edits = self.ws.edits();
        let nodes = &self.entries.nodes;
        // An entry within one that goes goes with it.
        let outermost: Vec<NodeId> = (0..nodes.len())
            .filter(|node| {
                self.marked[*node]
                    && !self.marked.iter().enumerate().any(|(other, marked)| {
                        *marked && other != *node && contains(nodes[other].span, nodes[*node].span)
                    })
            })
            .collect();
        let mut comma_lists = Vec::new();
        for node in outermost {
            let Node {
                span, list, exact, ..
            } = nodes[node];
            match list {
                Some(list) if self.entries.lists[list].commas => {
                    if !comma_lists.contains(&list) {
                        comma_lists.push(list);
                    }
                }
                _ if exact => edits.delete(span.start, span.end),
                _ => edits.delete_entry(span.start, span.end),
            }
        }
        // An entry separated from the next by a comma goes with the comma, and the last with the
        // comma before it.
        for list in comma_lists {
            let mut members: Vec<(SourceSpan, bool)> = self.entries.lists[list]
                .members
                .iter()
                .map(|member| (nodes[*member].span, self.marked[*member]))
                .collect();
            members.sort_by_key(|(span, _)| (span.start, span.end));
            if members.iter().all(|(_, gone)| *gone) {
                continue;
            }
            let mut index = 0;
            while index < members.len() {
                if !members[index].1 {
                    index += 1;
                    continue;
                }
                let first = index;
                while index < members.len() && members[index].1 {
                    index += 1;
                }
                match members.get(index) {
                    Some((next, _)) => edits.delete(members[first].0.start, next.start),
                    None => edits.delete(members[first - 1].0.end, members[index - 1].0.end),
                }
            }
        }
        edits
    }

    /// The span of the code as it was given that `span` of the code with `edits` made to it (or
    /// of the prelude of the world) came from.
    fn back(&self, edits: &EditSet, span: SourceSpan) -> SourceSpan {
        self.ws.span_back(self.world, edits, span)
    }

    fn definition_back(&self, edits: &EditSet, id: DefinitionId) -> DefinitionId {
        DefinitionId {
            kind: id.kind,
            name: id.name.map(|span| self.back(edits, span)),
        }
    }

    /// Takes out the entry where the code with `edits` made to it doesn't compile, for the
    /// reason that `error` gives. Fails if there's no such entry, or nothing more to take out.
    fn repair(&mut self, error: Error, edits: &EditSet) -> Result<(), Error> {
        let ws = self.ws;
        let failure = |error: Error| ws.compile_failure(error, self.world, edits);
        let located = ws.original_location(error.clone(), self.world, edits);
        let span = located.span.map(|span| SourceSpan {
            section: located.section,
            start: span.start.offset,
            end: span.end.offset,
        });
        let node = span
            .filter(|span| self.in_code(*span))
            .and_then(|span| self.entries.innermost(span));
        match node {
            Some(node) if !self.is_gone(node) => {
                let cause = Cause::new(span);
                self.mark(node, cause).map_err(|_| failure(error))
            }
            _ => Err(failure(error)),
        }
    }

    /// Checks the trace of the code with `edits` made to it, in the world after the removal:
    /// that no definition of the code has an error it didn't have, and that nothing refers to a
    /// definition that's gone. Where that isn't so, takes out more, and returns `true`.
    fn check(&mut self, after: &Trace, edits: &EditSet) -> Result<bool, Error> {
        let ws = self.ws;
        let mut more = false;
        let had_errors: HashSet<DefinitionId> = ws
            .trace
            .definition_errors
            .iter()
            .map(|(id, _)| *id)
            .collect();
        for (id, error) in &after.definition_errors {
            let id = self.definition_back(edits, *id);
            if had_errors.contains(&id) {
                continue;
            }
            let breaks = || {
                let described = ws.describe(RefTarget::Definition(id));
                ws.located(msg::definition_breaks(&described, error), id.name)
            };
            match self.entries.by_definition.get(&id) {
                Some(&node) if !self.is_gone(node) => {
                    self.mark(node, Cause::new(id.name)).map_err(|_| breaks())?;
                    more = true;
                }
                _ => return Err(breaks()),
            }
        }
        for reference in &after.references {
            let RefTarget::Definition(id) = reference.target else {
                continue;
            };
            let id = self.definition_back(edits, id);
            if !self.gone.definitions.contains(&id) {
                continue;
            }
            let span = reference.span().map(|span| self.back(edits, span));
            let node = span
                .filter(|span| self.in_code(*span))
                .and_then(|span| self.entries.innermost(span));
            let cause = Cause {
                span,
                target: Some(RefTarget::Definition(id)),
            };
            match node {
                Some(node) if !self.is_gone(node) => {
                    self.mark(node, cause)?;
                    more = true;
                }
                _ => {
                    let what = ws.describe(RefTarget::Definition(id));
                    let error = msg::still_refers(&what, self.text(span));
                    return Err(ws.located(error, span));
                }
            }
        }
        Ok(more)
    }
}
