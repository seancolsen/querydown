//! Unit tests for pre-base-table definitions (constants, functions, and custom comparisons) that
//! assert behavior not captured by the SQL-string corpus — principally the error cases.

use super::corpus_loader::build_options;
use super::get_test_resource;
use crate::{Compiler, Error};

fn compile_located(input: &str) -> Result<String, Error> {
    let schema_json = get_test_resource("issue_schema.json");
    let options = build_options(crate::options::IdentifierResolution::Flexible, "postgres");
    let compiler = Compiler::new(&schema_json, options).unwrap();
    compiler.compile(input.to_string()).map(|r| r.sql)
}

/// Compiles `input`, reporting only the message of any error.
fn compile(input: &str) -> Result<String, String> {
    compile_located(input).map_err(|e| e.message)
}

/// Compiles `input` (which must succeed) with strict identifier resolution.
fn compile_strict(input: &str) -> String {
    let schema_json = get_test_resource("issue_schema.json");
    let options = build_options(crate::options::IdentifierResolution::Strict, "postgres");
    let compiler = Compiler::new(&schema_json, options).unwrap();
    compiler.compile(input.to_string()).unwrap().sql
}

/// Compiles `input` (which must succeed), with each run of whitespace in the SQL collapsed to a space.
fn compile_flat(input: &str) -> String {
    let sql = compile(input).unwrap();
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The byte offset in `input` at which compiling it fails, and the text located there.
fn error_location(input: &str) -> (usize, &str) {
    let err = compile_located(input).unwrap_err();
    let span = err.span.expect("the error should be located");
    (span.start.offset, &input[span.range()])
}

#[test]
fn unknown_variable_is_rejected() {
    let err = compile("#issues author:@missing").unwrap_err();
    assert!(err.contains("missing"), "got: {err}");
}

#[test]
fn constant_is_inlined() {
    let sql = compile("@n = 1234\n#issues author:@n").unwrap();
    assert!(sql.contains("= 1234"), "got: {sql}");
}

#[test]
fn function_wrong_arg_count_is_rejected() {
    // `add` expects two parameters, but the call supplies only one (the piped-in value).
    let err = compile("@@add = @a @b => @a + @b\n#issues $id|add").unwrap_err();
    assert!(err.contains("argument"), "got: {err}");
}

#[test]
fn custom_comparison_definition_with_unknown_table_is_rejected() {
    let err = compile("#nonexistent.foo:@x = id:@x\n#issues $title").unwrap_err();
    assert!(err.contains("nonexistent"), "got: {err}");
}

#[test]
fn custom_comparison_operator_cannot_be_switched_when_body_uses_other_operators() {
    // The body uses `:=`, so the comparison must be called exactly as defined (with `:`). Calling
    // it with the regex operator is rejected.
    let input = "#issues.participant:@x = author.username:=@x\n#issues participant:~david";
    let err = compile(input).unwrap_err();
    assert!(err.contains("participant"), "got: {err}");
}

#[test]
fn custom_comparison_operator_can_be_switched_when_body_is_all_match() {
    // The body uses only `:`, so the comparison may be called with a switched operator.
    let input = "#issues.commenter:@x = ++#comments{user.username:@x}\n#issues commenter:=alice";
    assert!(compile(input).is_ok());
}

#[test]
fn sections_parsed_in_isolation_compile_like_a_whole_query() {
    // Parsing each section independently and reassembling with `Query::from_parts`, then compiling
    // via `compile_query`, produces the same SQL as compiling the equivalent whole-query string.
    use querydown_parser::ast::Query;
    use querydown_parser::{parse_conditions, parse_definitions, parse_display, parse_sorting};

    let schema_json = get_test_resource("issue_schema.json");
    let options = build_options(crate::options::IdentifierResolution::Flexible, "postgres");
    let compiler = Compiler::new(&schema_json, options).unwrap();

    let query = Query::from_parts(
        "issues".to_string(),
        parse_definitions("@n = 1234").unwrap(),
        parse_conditions("author:@n").unwrap(),
        parse_sorting(r"\\id \d").unwrap(),
        parse_display("$id $title").unwrap(),
    );
    let from_sections = compiler.compile_query(query).unwrap().sql;

    let whole = compile("@n = 1234\n#issues author:@n \\\\id \\d $id $title").unwrap();

    assert_eq!(from_sections, whole);
}

#[test]
fn constant_from_subquery_is_inlined_as_scalar_subquery() {
    // A constant defined with `#( ... )` inlines as a parenthesized scalar subquery wherever it is
    // referenced.
    let sql = compile("@latest = #( #comments $created_at%max )\n#issues created_at:>@latest $id")
        .unwrap();
    assert!(
        sql.contains(r#"> (SELECT"#) && sql.contains(r#"max("comments"."created_at")"#),
        "got: {sql}"
    );
}

#[test]
fn user_defined_table_is_usable_as_a_base_table() {
    // A user-defined table compiles to a CTE that the main query reads from as its base table.
    let sql = compile(
        "#project_counts = #( #issues $project \\g $%count -> issue_count )\n\
         #project_counts issue_count:>=10 $project",
    )
    .unwrap();
    assert!(sql.contains(r#""project_counts" AS ("#), "got: {sql}");
    assert!(sql.contains(r#"FROM "project_counts""#), "got: {sql}");
    assert!(
        sql.contains(r#""project_counts"."issue_count" >= 10"#),
        "got: {sql}"
    );
}

#[test]
fn user_defined_table_can_reference_an_earlier_one() {
    // A user-defined table may use a previously-defined user-defined table as its base table.
    let sql = compile(
        "#a = #( #issues $project \\g $%count -> n )\n\
         #b = #( #a n:>=5 $project )\n\
         #b $project",
    )
    .unwrap();
    assert!(sql.contains(r#""a" AS ("#), "got: {sql}");
    assert!(sql.contains(r#""b" AS ("#), "got: {sql}");
    assert!(sql.contains(r#"FROM "a""#), "got: {sql}");
    assert!(sql.contains(r#"FROM "b""#), "got: {sql}");
}

#[test]
fn user_defined_table_with_unknown_base_table_is_rejected() {
    let err = compile("#foo = #( #nonexistent $id )\n#foo $id").unwrap_err();
    assert!(err.contains("nonexistent"), "got: {err}");
}

// Self-referential definitions used to recurse until the stack overflowed, crashing the process (or,
// in the WebAssembly build, the whole module). They are now reported as errors.

#[test]
fn constant_defined_in_terms_of_itself_is_rejected() {
    let err = compile("@a = @a + 1\n#issues $@a").unwrap_err();
    assert_eq!(err, "The constant `@a` is defined in terms of itself.");
    let err = compile("@a = @b\n@b = @a\n#issues $@a").unwrap_err();
    assert_eq!(err, "The constant `@a` is defined in terms of itself.");
}

#[test]
fn self_reference_is_located_where_it_closes_the_cycle() {
    // The reference within the definition itself, rather than the use of the definition.
    assert_eq!(error_location("@a = 1 + @a\n#issues $@a"), (9, "@a"));
    assert_eq!(
        error_location("@@f = @x => @x|f\n#issues $id|f"),
        (14, "|f")
    );
    assert_eq!(
        error_location("#issues.foo = 1 + foo\n#issues $foo"),
        (18, "foo")
    );
}

#[test]
fn recursive_function_is_rejected() {
    let err = compile("@@f = @x => @x|f\n#issues $id|f").unwrap_err();
    assert_eq!(
        err,
        "The function `f` calls itself, but functions can't be recursive."
    );
    let err = compile("@@f = @x => @x|g\n@@g = @x => @x|f\n#issues $id|f").unwrap_err();
    assert_eq!(
        err,
        "The function `f` calls itself, but functions can't be recursive. (The cycle is `f` → `g` \
         → `f`.)"
    );
}

#[test]
fn computed_column_defined_in_terms_of_itself_is_rejected() {
    let err = compile("#issues.foo = foo + 1\n#issues $foo").unwrap_err();
    assert_eq!(
        err,
        "The computed column `foo` on the table `issues` is defined in terms of itself."
    );
    let err = compile("#issues.foo = bar\n#issues.bar = foo\n#issues $foo").unwrap_err();
    assert!(
        err.ends_with("(The cycle is `issues.foo` → `issues.bar` → `issues.foo`.)"),
        "got: {err}"
    );
    // Type inference also expands computed columns (e.g. to decide how `:` compares), and must not
    // recurse forever either.
    assert!(compile("#issues.foo = foo\n#issues foo:1").is_err());
}

#[test]
fn computed_column_defined_in_terms_of_itself_via_an_aggregate_is_rejected() {
    let input = "#projects.a = #issues.b%max\n#issues.b = project.a\n#projects $a";
    let err = compile(input).unwrap_err();
    assert!(
        err.ends_with("(The cycle is `projects.a` → `issues.b` → `projects.a`.)"),
        "got: {err}"
    );
    // The same cycle, entered while inferring the aggregate's type.
    assert!(compile("#projects.a = #issues.b%max\n#issues.b = project.a\n#projects a:1").is_err());
}

#[test]
fn computed_column_across_a_to_many_path_requires_an_aggregate() {
    let err = compile("#issues.big = id:>100\n#projects $#issues.big").unwrap_err();
    assert_eq!(err, "The column `big` requires an aggregate function.");
}

#[test]
fn unknown_column_across_a_to_many_path_is_still_rejected() {
    let err = compile("#issues.big = id:>100\n#projects $#issues.nope%max").unwrap_err();
    assert_eq!(err, "Column `nope` not found within table `issues`.");
}

#[test]
fn custom_comparison_defined_in_terms_of_itself_is_rejected() {
    let err = compile("#issues.c:@x = c:@x\n#issues c:1").unwrap_err();
    assert_eq!(
        err,
        "The custom comparison `c` on the table `issues` is defined in terms of itself."
    );
}

#[test]
fn default_text_search_defined_in_terms_of_itself_is_rejected() {
    // `zzz` is a bare word — i.e. a default text search — within the default text search's own
    // definition.
    let input = "#issues.__querydown_default_text_search:@x = [ title:@x zzz ]\n#issues hello";
    let err = compile(input).unwrap_err();
    assert!(
        err.starts_with(
            "The default text search for the table `issues` is defined in terms of itself."
        ),
        "got: {err}"
    );
}

#[test]
fn function_parameter_may_be_bound_to_a_variable_of_the_same_name() {
    // The argument `@x` refers to the constant, not to the parameter it is bound to. This used to
    // recurse forever.
    let sql = compile("@x = 1\n@@double = @x => @x * 2\n#issues $@x|double").unwrap();
    assert!(sql.contains("1 * 2"), "got: {sql}");
    let sql = compile("@@f = @x => @x|g\n@@g = @x => @x + 1\n#issues $id|f").unwrap();
    assert!(sql.contains(r#""issues"."id" + 1"#), "got: {sql}");
}

// The order of definitions, and what happens when a name is defined more than once. See "Order of
// definitions" and the sections after it in docs/language.md.

#[test]
fn definitions_may_refer_to_definitions_after_them() {
    // A constant, using a constant defined after it.
    let sql = compile("@b = @a + 1\n@a = 1\n#issues $@b").unwrap();
    assert!(sql.contains("1 + 1"), "got: {sql}");
    // A function, calling a function and using a constant that are defined after it.
    let sql = compile("@@f = @x => @x|g + @k\n@@g = @x => @x * 2\n@k = 5\n#issues $id|f").unwrap();
    assert!(sql.contains(r#""issues"."id" * 2 + 5"#), "got: {sql}");
    // A computed column, using a computed column and a constant that are defined after it.
    let sql = compile("#issues.a = b + @k\n#issues.b = id\n@k = 3\n#issues $a").unwrap();
    assert!(sql.contains(r#""issues"."id" + 3"#), "got: {sql}");
    // A custom comparison, using a custom comparison and a computed column defined after it.
    let sql = compile(
        "#issues.c:@x = d:@x\n#issues.d:@x = e:@x\n#issues.e = description\n#issues c:foo $id",
    )
    .unwrap();
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
}

#[test]
fn the_order_of_definitions_does_not_change_the_sql() {
    let forwards =
        "@k = 2\n@@f = @x => @x * @k\n#issues.a = id|f\n#issues.c:@x = a:@x\n#issues c:4";
    let backwards =
        "#issues.c:@x = a:@x\n#issues.a = id|f\n@@f = @x => @x * @k\n@k = 2\n#issues c:4";
    assert_eq!(compile(forwards).unwrap(), compile(backwards).unwrap());
}

#[test]
fn the_last_definition_of_a_name_wins() {
    let sql = compile_flat("@a = 1\n@a = 2\n#issues $@a");
    assert!(sql.contains("SELECT 2 FROM"), "got: {sql}");
    let sql = compile("@@f = @x => @x + 1\n@@f = @x => @x + 2\n#issues $id|f").unwrap();
    assert!(sql.contains(r#""issues"."id" + 2"#), "got: {sql}");
    let sql = compile("#issues.a = id + 1\n#issues.a = id + 2\n#issues $a").unwrap();
    assert!(sql.contains(r#""issues"."id" + 2"#), "got: {sql}");
    let sql = compile("#issues.c:@x = title:@x\n#issues.c:@x = description:@x\n#issues c:foo $id")
        .unwrap();
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
    assert!(!sql.contains(r#"lower("issues"."title""#), "got: {sql}");
    let sql = compile(
        "#issues.__querydown_default_text_search:@x = title:@x\n\
         #issues.__querydown_default_text_search:@x = description:@x\n\
         #issues foo $id",
    )
    .unwrap();
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
    assert!(!sql.contains(r#"lower("issues"."title""#), "got: {sql}");
}

#[test]
fn a_redefinition_applies_to_the_definitions_before_it() {
    // `@b` is written between the two definitions of `@a`, but uses the last one, like everything
    // else in the query.
    let sql = compile_flat("@a = 1\n@b = @a\n@a = 2\n#issues $@b");
    assert!(sql.contains("SELECT 2 FROM"), "got: {sql}");
    let sql =
        compile("@@f = @x => @x + 1\n#issues.a = id|f\n@@f = @x => @x + 2\n#issues $a").unwrap();
    assert!(sql.contains(r#""issues"."id" + 2"#), "got: {sql}");
}

#[test]
fn a_redefinition_cannot_build_on_the_definition_it_replaces() {
    let input = "@a = 1\n@a = @a + 1\n#issues $@a";
    assert_eq!(
        compile(input).unwrap_err(),
        "The constant `@a` is defined in terms of itself."
    );
    assert_eq!(error_location(input), (12, "@a"));
    let err = compile("@@f = @x => @x + 1\n@@f = @x => @x|f\n#issues $id|f").unwrap_err();
    assert_eq!(
        err,
        "The function `f` calls itself, but functions can't be recursive."
    );
    let err = compile("#issues.a = id\n#issues.a = a + 1\n#issues $a").unwrap_err();
    assert_eq!(
        err,
        "The computed column `a` on the table `issues` is defined in terms of itself."
    );
}

#[test]
fn each_kind_of_definition_has_names_of_its_own() {
    // A constant and a function.
    let sql = compile("@f = 1\n@@f = @x => @x + 10\n#issues $@f|f").unwrap();
    assert!(sql.contains("1 + 10"), "got: {sql}");
    // Computed columns of different tables.
    let sql =
        compile("#issues.size = id\n#projects.size = id + 1\n#issues $size $project.size").unwrap();
    assert!(sql.contains(r#""issues"."id","#), "got: {sql}");
    assert!(sql.contains(r#""projects"."id" + 1"#), "got: {sql}");
    // A computed column and a custom comparison of the same table: the custom comparison on the
    // left-hand side of a comparison, and the computed column elsewhere.
    let sql = compile_flat("#issues.a = title\n#issues.a:@x = description:@x\n#issues a:foo $a");
    assert!(
        sql.contains(r#"SELECT "issues"."title" FROM"#),
        "got: {sql}"
    );
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
}

// A definition named like a built-in function or a real column takes its place. See "Names that
// don't clash" in docs/language.md.

#[test]
fn a_user_function_takes_the_place_of_a_built_in_function() {
    // Applied with a pipe, with arguments, and called directly.
    let sql = compile("@@floor = @x => @x * 2\n#issues $id|floor").unwrap();
    assert!(sql.contains(r#""issues"."id" * 2"#), "got: {sql}");
    assert!(!sql.contains("FLOOR"), "got: {sql}");
    let sql = compile("@@round = @x @n => @x + @n\n#issues $id|round(2)").unwrap();
    assert!(sql.contains(r#""issues"."id" + 2"#), "got: {sql}");
    let sql = compile("@@floor = @x => @x * 2\n#issues $@@floor(id)").unwrap();
    assert!(sql.contains(r#""issues"."id" * 2"#), "got: {sql}");
    // Within a function given to `map`.
    let sql = compile(
        "@@uppercase = @x => @x|lowercase\n#issues $#labels.name%list|map(@n => @n|uppercase)",
    )
    .unwrap();
    assert!(sql.contains("lower("), "got: {sql}");
    assert!(!sql.contains("upper("), "got: {sql}");
    // Type inference uses it too: this `length` is text, so `:` looks for text within it.
    let sql = compile("@@length = @x => @x|uppercase\n#issues title|length:foo $id").unwrap();
    assert!(sql.contains("strpos("), "got: {sql}");
    // Aggregate functions are applied with `%`, which a user-defined function never is.
    let sql = compile("@@max = @x => @x + 1\n#projects $#issues.id%max $id|max").unwrap();
    assert!(sql.contains(r#"max("issues"."id")"#), "got: {sql}");
    assert!(sql.contains(r#""projects"."id" + 1"#), "got: {sql}");
}

#[test]
fn a_computed_column_takes_the_place_of_a_real_column() {
    let definition = "#issues.title = id\n";
    let compile = |query: &str| compile_flat(&format!("{definition}{query}"));
    // A result column, a condition, and sorting.
    let sql = compile("#issues title:5 \\\\title $title");
    assert!(!sql.contains(r#""issues"."title""#), "got: {sql}");
    assert!(sql.contains(r#"WHERE "issues"."id" = 5"#), "got: {sql}");
    assert!(sql.contains(r#"ORDER BY "issues"."id""#), "got: {sql}");
    // Grouping, and an aggregate of the records being queried.
    let sql = compile("#issues $title \\g $title%max");
    assert!(sql.contains(r#"max("issues"."id")"#), "got: {sql}");
    assert!(sql.contains(r#"GROUP BY "issues"."id""#), "got: {sql}");
    // Across a relationship to one record, and to many.
    let sql = compile("#comments $issue.title");
    assert!(sql.contains(r#"SELECT "issues"."id" FROM"#), "got: {sql}");
    let sql = compile("#users $#issues.title%max");
    assert!(sql.contains(r#"max("issues"."id")"#), "got: {sql}");
    // Within another definition.
    let sql = compile("#issues.next = title + 1\n#issues $next");
    assert!(sql.contains(r#""issues"."id" + 1"#), "got: {sql}");
    // The SQL that the compiler writes for itself uses the real columns: here, the `pk` of the CTE
    // and the join to it use `author`, which a computed column hides.
    let sql = compile_flat("#issues.author = 1\n#users $#issues.author%max");
    assert!(sql.contains(r#""issues"."author" AS "pk""#), "got: {sql}");
    assert!(sql.contains("max(1)"), "got: {sql}");
}

#[test]
fn a_column_glob_shows_a_computed_column_in_place_of_the_real_column_it_hides() {
    let sql = compile_flat("#issues.title = id\n#issues $*");
    assert!(
        sql.contains(r#"SELECT "issues"."id", "issues"."id", "issues"."description","#),
        "got: {sql}"
    );
    let sql = compile_flat("#users.username = id\n#issues $author.*");
    assert!(
        sql.contains(r#"SELECT "users"."id", "users"."id", "users"."email","#),
        "got: {sql}"
    );
    // A column of the glob named in its parentheses is the computed column too.
    let sql = compile_flat("#issues.title = id\n#issues $*(title \\sd)");
    assert!(sql.contains(r#"ORDER BY "issues"."id" DESC"#), "got: {sql}");
}

#[test]
fn a_computed_column_hides_a_link_column() {
    let sql = compile_flat("#issues.author = id\n#issues $author");
    assert!(sql.contains(r#"SELECT "issues"."id" FROM"#), "got: {sql}");
    let input = "#issues.author = id\n#issues $author.username";
    let err = compile_located(input).unwrap_err();
    assert_eq!(
        err.message,
        "The computed column `author` on the table `issues` isn't a link, so it can only appear at \
         the end of a path."
    );
    assert_eq!(
        err.hint.as_deref(),
        Some(
            "The computed column takes the place of the real column `author`, which links to the \
             table `users`. To follow that link, give the computed column another name."
        )
    );
    assert_eq!(error_location(input), (36, "username"));
    // A computed column that hides a column that isn't a link isn't one either.
    let err = compile_located("#issues.title = id\n#issues $title.id").unwrap_err();
    assert_eq!(err.hint, None);
}

#[test]
fn a_custom_comparison_takes_the_place_of_a_real_column() {
    let sql = compile("#issues.title:@x = description:@x\n#issues title:foo $id").unwrap();
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
    assert!(!sql.contains("title"), "got: {sql}");
    // Across a relationship.
    let sql = compile("#issues.title:@x = description:@x\n#comments issue.title:foo $id").unwrap();
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
    // A link column, which takes the place of its linked record comparison too.
    let sql = compile_flat(
        "#users.__querydown_linked_record_comparison:@x = username:@x\n\
         #issues.author:@x = id:@x\n\
         #issues author:3 $id",
    );
    assert!(sql.contains(r#"WHERE "issues"."id" = 3"#), "got: {sql}");
}

#[test]
fn a_default_text_search_searches_the_real_columns() {
    // It isn't written in terms of the columns' names, so the definitions that hide them don't
    // apply.
    let sql =
        compile("#issues.title = id\n#issues.description:@x = id:@x\n#issues foo $id").unwrap();
    assert!(sql.contains(r#"lower("issues"."title""#), "got: {sql}");
    assert!(
        sql.contains(r#"lower("issues"."description""#),
        "got: {sql}"
    );
    let sql = compile("#users.username = id\n#issues author{foo} $id").unwrap();
    assert!(sql.contains(r#"lower("users"."username""#), "got: {sql}");
}

#[test]
fn a_definition_cannot_use_what_it_hides() {
    let input = "#issues.title = title|uppercase\n#issues $title";
    let err = compile_located(input).unwrap_err();
    assert_eq!(
        err.message,
        "The computed column `title` on the table `issues` is defined in terms of itself."
    );
    assert_eq!(
        err.hint.as_deref(),
        Some(
            "The computed column `title` takes the place of the real column `title`, even within \
             its own definition. To use the real column, give the computed column another name."
        )
    );
    assert_eq!(error_location(input), (16, "title"));

    let input = "#issues.title:@x = title:@x\n#issues title:foo";
    let err = compile_located(input).unwrap_err();
    assert_eq!(
        err.message,
        "The custom comparison `title` on the table `issues` is defined in terms of itself."
    );
    assert_eq!(
        err.hint.as_deref(),
        Some(
            "The custom comparison `title` takes the place of the real column `title` on the left \
             of a comparison, even within its own definition. To compare the real column, give the \
             custom comparison another name."
        )
    );
    assert_eq!(error_location(input), (19, "title:@x"));

    let input = "@@floor = @x => @x|floor\n#issues $id|floor";
    let err = compile_located(input).unwrap_err();
    assert_eq!(
        err.message,
        "The function `floor` calls itself, but functions can't be recursive."
    );
    assert_eq!(
        err.hint.as_deref(),
        Some(
            "The function `floor` takes the place of the built-in function `floor`, even within \
             its own definition. To use the built-in function, give this function another name."
        )
    );
    assert_eq!(error_location(input), (18, "|floor"));

    // Nor can another definition that it's used in.
    let err = compile_located("#issues.title = a\n#issues.a = title\n#issues $title").unwrap_err();
    assert!(err
        .message
        .ends_with("(The cycle is `issues.title` → `issues.a` → `issues.title`.)"));
    assert!(err.hint.is_some());
    // A definition that hides nothing gets no hint.
    let err = compile_located("#issues.foo = foo\n#issues $foo").unwrap_err();
    assert_eq!(err.hint, None);
}

#[test]
fn a_definition_hides_what_its_name_resolves_to() {
    // With flexible identifier resolution, `title` resolves to the computed column `Title`.
    let sql = compile("#issues.Title = id\n#issues $title").unwrap();
    assert!(!sql.contains(r#""issues"."title""#), "got: {sql}");
    let sql = compile("#issues.Title:@x = description:@x\n#issues title:foo $id").unwrap();
    assert!(!sql.contains(r#""issues"."title""#), "got: {sql}");
    // With strict identifier resolution, it doesn't, so it's the real column.
    let sql = compile_strict("#issues.Title = id\n#issues $title");
    assert!(sql.contains(r#""issues"."title""#), "got: {sql}");
    let sql = compile_strict("#issues.Title:@x = description:@x\n#issues title:foo $id");
    assert!(sql.contains(r#"lower("issues"."title""#), "got: {sql}");
    // Function names are always matched exactly.
    let sql = compile("@@Floor = @x => @x * 2\n#issues $id|floor").unwrap();
    assert!(sql.contains("FLOOR"), "got: {sql}");
}

#[test]
fn parameters_and_locals_hide_constants_of_the_same_name() {
    let sql = compile("@x = 1\n@@double = @x => @x * 2\n#issues $id|double").unwrap();
    assert!(sql.contains(r#""issues"."id" * 2"#), "got: {sql}");
    // Outside the function, `@y` is still the constant.
    let sql = compile_flat("@y = 1\n@@f = @x =>\n  @y = @x * 2\n  @y\n#issues $id|f $@y");
    assert!(
        sql.contains(r#"SELECT "issues"."id" * 2, 1 FROM"#),
        "got: {sql}"
    );
}

#[test]
fn locals_within_a_function_are_read_in_order() {
    // A local can reuse an earlier name, and build on the value it replaces.
    let sql = compile("@@f = @x =>\n  @y = @x + 1\n  @y = @y * 2\n  @y\n#issues $id|f").unwrap();
    assert!(sql.contains(r#"("issues"."id" + 1) * 2"#), "got: {sql}");
    let sql = compile("@@f = @x =>\n  @x = @x * 2\n  @x * @x\n#issues $id|f").unwrap();
    assert!(
        sql.contains(r#""issues"."id" * 2 * ("issues"."id" * 2)"#),
        "got: {sql}"
    );
    // A local can't see the locals after it.
    let err = compile("@@f = @x =>\n  @y = @z\n  @z = @x\n  @y\n#issues $id|f").unwrap_err();
    assert!(err.contains("@z"), "got: {err}");
}

/// Compiles `input` (which must succeed) for DuckDB, with flexible identifier resolution.
fn compile_duckdb(input: &str) -> String {
    let schema_json = get_test_resource("issue_schema.json");
    let options = build_options(crate::options::IdentifierResolution::Flexible, "duckdb");
    let compiler = Compiler::new(&schema_json, options).unwrap();
    compiler.compile(input.to_string()).unwrap().sql
}

/// How many CTEs named `name` the SQL defines.
fn ctes_named(sql: &str, name: &str) -> usize {
    sql.matches(&format!(r#""{name}" AS ("#)).count()
}

/// Where the SQL defines the CTE named `name`.
fn cte_position(sql: &str, name: &str) -> usize {
    sql.find(&format!(r#""{name}" AS ("#))
        .unwrap_or_else(|| panic!("no CTE `{name}` in: {sql}"))
}

#[test]
fn a_user_defined_table_can_use_one_defined_after_it() {
    let sql = compile_flat("#b = #( #a $id )\n#a = #( #issues $id )\n#b $id");
    assert!(
        sql.contains(r#""b" AS ( SELECT "a"."id" AS "id" FROM "a" )"#),
        "got: {sql}"
    );
    // Its CTE comes after that of the table it uses.
    assert!(
        cte_position(&sql, "a") < cte_position(&sql, "b"),
        "got: {sql}"
    );
    // As the base table of a query of a union, too.
    let sql = compile_flat(
        "#all = #( #issues $id +++ #later $id )\n#later = #( #projects $id )\n#all $id",
    );
    assert!(
        sql.contains(r#"UNION ALL SELECT "later"."id" FROM "later""#),
        "got: {sql}"
    );
    assert!(
        cte_position(&sql, "later") < cte_position(&sql, "all"),
        "got: {sql}"
    );
}

#[test]
fn user_defined_tables_keep_the_order_they_are_written_in_where_they_can() {
    let sql = compile(
        "#w = #( #issues $id )\n#x = #( #projects $id )\n#y = #( #x $id )\n#z = #( #issues $id )\n\
         #y $id",
    )
    .unwrap();
    let positions: Vec<usize> = ["w", "x", "y", "z"]
        .iter()
        .map(|name| cte_position(&sql, name))
        .collect();
    assert!(positions.is_sorted(), "got: {sql}");
    // A table moves only as far as it must: here `a` goes before `b`, which uses it, and `c`
    // stays after `b`.
    let sql = compile(
        "#b = #( #a $id )\n#c = #( #issues $id )\n#a = #( #issues $id )\n#d = #( #b $id )\n#d $id",
    )
    .unwrap();
    let positions: Vec<usize> = ["a", "b", "c", "d"]
        .iter()
        .map(|name| cte_position(&sql, name))
        .collect();
    assert!(positions.is_sorted(), "got: {sql}");
}

#[test]
fn the_last_definition_of_a_user_defined_table_wins() {
    let sql = compile_flat("#a = #( #issues $id )\n#a = #( #issues $title )\n#a $title");
    assert_eq!(ctes_named(&sql, "a"), 1, "got: {sql}");
    assert!(
        sql.contains(r#""a" AS ( SELECT "issues"."title" AS "title""#),
        "got: {sql}"
    );
    // The replaced definition isn't compiled at all, so it may have mistakes.
    let sql = compile_flat("#a = #( #nonexistent $id )\n#a = #( #issues $title )\n#a $title");
    assert!(!sql.contains("nonexistent"), "got: {sql}");
    // It counts in the tables written before it, too.
    let sql =
        compile_flat("#a = #( #issues $id )\n#b = #( #a $* )\n#a = #( #issues $title )\n#b $title");
    assert_eq!(ctes_named(&sql, "a"), 1, "got: {sql}");
    assert!(
        sql.contains(r#""b" AS ( SELECT "a"."title" AS "title""#),
        "got: {sql}"
    );
    assert!(!sql.contains(r#""issues"."id""#), "got: {sql}");
    assert!(
        cte_position(&sql, "a") < cte_position(&sql, "b"),
        "got: {sql}"
    );
    // With flexible identifier resolution, names that resolve to each other are the same name.
    let sql = compile_flat(
        "#my_table = #( #issues $id )\n#MyTable = #( #issues $title )\n#my_table $title",
    );
    assert_eq!(ctes_named(&sql, "MyTable"), 1, "got: {sql}");
    assert_eq!(ctes_named(&sql, "my_table"), 0, "got: {sql}");
    assert!(
        sql.ends_with(r#"SELECT "MyTable"."title" FROM "MyTable";"#),
        "got: {sql}"
    );
}

#[test]
fn a_user_defined_table_takes_the_place_of_a_table_of_the_schema() {
    // The table's CTE has another name, so that it doesn't hide the table of the schema in the SQL,
    // and the query reads from it under the user-defined table's name.
    let sql = compile_flat("#users = #( #issues $id )\n#users $id");
    assert!(
        sql.starts_with(r#"WITH "users_1" AS ( SELECT "issues"."id" AS "id" FROM "issues" )"#),
        "got: {sql}"
    );
    assert!(
        sql.ends_with(r#"SELECT "users"."id" FROM "users_1" AS "users";"#),
        "got: {sql}"
    );
    // As the base table of a query of a union, and of another user-defined table's query.
    let sql = compile_flat("#users = #( #issues $id )\n#projects $id +++ #users $id");
    assert!(
        sql.ends_with(r#"UNION ALL SELECT "users"."id" FROM "users_1" AS "users";"#),
        "got: {sql}"
    );
    let sql = compile_flat("#t = #( #users $id )\n#users = #( #issues $id )\n#t $id");
    assert!(
        sql.contains(r#""t" AS ( SELECT "users"."id" AS "id" FROM "users_1" AS "users" )"#),
        "got: {sql}"
    );
    // With conditions that use window functions, which read from a CTE of their own.
    let sql = compile_flat("#issues = #( #projects $id )\n#issues %%(id\\sd)%row_number:1 $id");
    assert!(
        sql.contains(r#""qdwin_src" AS ( SELECT "issues"."id", row_number()"#),
        "got: {sql}"
    );
    assert!(
        sql.contains(r#"FROM "issues_1" AS "issues" )"#),
        "got: {sql}"
    );
    assert!(
        sql.contains(r#"FROM "qdwin_src" AS "issues" WHERE"#),
        "got: {sql}"
    );
    // With flexible identifier resolution, a name that resolves to the user-defined table's name.
    let sql = compile_flat("#Users = #( #issues $id )\n#users $id");
    assert!(
        sql.ends_with(r#"SELECT "Users"."id" FROM "Users_1" AS "Users";"#),
        "got: {sql}"
    );
    // A table in another schema is written with its schema, so it's never hidden.
    let sql = compile_flat("#invoices = #( #issues $id )\n#/billing/invoices $id");
    assert!(
        sql.ends_with(r#"FROM "billing"."invoices" AS "invoices";"#),
        "got: {sql}"
    );
}

#[test]
fn a_relationship_goes_to_the_table_of_the_schema_whatever_the_user_defined_tables() {
    let sql = compile_flat("#users = #( #issues $id )\n#issues $author.username");
    assert!(sql.starts_with(r#"WITH "users_1" AS ("#), "got: {sql}");
    assert_eq!(ctes_named(&sql, "users"), 0, "got: {sql}");
    assert!(
        sql.contains(r#"LEFT JOIN "users" ON "issues"."author" = "users"."id""#),
        "got: {sql}"
    );
    // And to many related records.
    let sql = compile_flat("#comments = #( #issues $id )\n#issues $#comments");
    assert_eq!(ctes_named(&sql, "comments"), 0, "got: {sql}");
    assert!(sql.contains(r#"FROM "comments" GROUP BY"#), "got: {sql}");
    // DuckDB compares names without regard to case, even quoted, so `Users` would hide `users`.
    let sql = compile_duckdb("#Users = #( #issues $id )\n#issues $author.username");
    assert!(sql.starts_with("WITH\n  \"Users_1\" AS ("), "got: {sql}");
}

#[test]
fn a_user_defined_table_defined_in_terms_of_itself_is_rejected() {
    // Within its own definition, the name refers to the user-defined table, even when the schema
    // has a table of that name.
    let input = "#issues = #( #issues status:open $* )\n#issues $title";
    let err = compile_located(input).unwrap_err();
    assert_eq!(
        err.message,
        "The user-defined table `#issues` is defined in terms of itself."
    );
    assert_eq!(
        err.hint.as_deref(),
        Some(
            "The user-defined table `#issues` takes the place of the table `issues` of the \
             schema, even within its own definition. To use the real table, give the \
             user-defined table another name."
        )
    );
    assert_eq!(error_location(input), (13, "#issues"));
    // A table that hides nothing gets no hint.
    let err = compile_located("#t = #( #t $id )\n#t $id").unwrap_err();
    assert_eq!(
        err.message,
        "The user-defined table `#t` is defined in terms of itself."
    );
    assert_eq!(err.hint, None);
    // Through a query of a union.
    let input = "#t = #( #issues $id +++ #t $id )\n#t $id";
    assert_eq!(error_location(input), (24, "#t"));
    // Through other user-defined tables, located where the cycle closes.
    let input = "#a = #( #b $id )\n#b = #( #a $id )\n#a $id";
    assert_eq!(
        compile(input).unwrap_err(),
        "The user-defined table `#a` is defined in terms of itself. (The cycle is `#a` → `#b` → \
         `#a`.)"
    );
    assert_eq!(error_location(input), (25, "#a"));
    let input = "#a = #( #b $id )\n#b = #( #c $id )\n#c = #( #a $id )\n#issues $id";
    assert_eq!(
        compile(input).unwrap_err(),
        "The user-defined table `#a` is defined in terms of itself. (The cycle is `#a` → `#b` → \
         `#c` → `#a`.)"
    );
    assert_eq!(error_location(input), (42, "#a"));
    // A table that the cycle starts from, but that isn't part of it, isn't named.
    let input = "#x = #( #a $id )\n#a = #( #b $id )\n#b = #( #a $id )\n#x $id";
    assert_eq!(
        compile(input).unwrap_err(),
        "The user-defined table `#a` is defined in terms of itself. (The cycle is `#a` → `#b` → \
         `#a`.)"
    );
    // The replaced definition of a name isn't part of any cycle.
    let sql = compile("#a = #( #a $id )\n#a = #( #issues $id )\n#a $id").unwrap();
    assert_eq!(ctes_named(&sql, "a"), 1, "got: {sql}");
}

#[test]
fn a_user_defined_table_can_have_the_name_of_a_cte_that_the_compiler_makes() {
    // Each of these names one of the compiler's own CTEs, which takes another name instead.
    let sql = compile_flat("#cte0 = #( #issues $id )\n#projects $id $#issues");
    assert_eq!(ctes_named(&sql, "cte0"), 1, "got: {sql}");
    assert!(
        sql.contains(r#"LEFT JOIN "cte1" ON "projects"."id" = "cte1"."pk""#),
        "got: {sql}"
    );
    let sql = compile_flat("#pipe0 = #( #issues $id )\n#issues $id ~~~ $id");
    assert_eq!(ctes_named(&sql, "pipe0"), 1, "got: {sql}");
    assert!(
        sql.ends_with(r#"SELECT "pipe1"."id" FROM "pipe1";"#),
        "got: {sql}"
    );
    let sql = compile_flat("#qdwin_src = #( #issues $id )\n#issues %%(id\\sd)%row_number:1 $id");
    assert_eq!(ctes_named(&sql, "qdwin_src"), 1, "got: {sql}");
    assert!(
        sql.contains(r#"FROM "qdwin_src_1" AS "issues""#),
        "got: {sql}"
    );
    let sql = compile_flat(
        "#distinct_values = #( #issues $id )\n#issues $#comments.user.username%list(\\\\created_at%min)",
    );
    assert_eq!(ctes_named(&sql, "distinct_values"), 1, "got: {sql}");
    assert_eq!(ctes_named(&sql, "distinct_values_1"), 1, "got: {sql}");
    // The compiler's CTEs within a user-defined table's own query avoid the names too, since they
    // would hide the user-defined table there.
    let sql = compile_flat("#pipe0 = #( #issues $id )\n#t = #( #pipe0 $id ~~~ $id )\n#t $id");
    assert_eq!(ctes_named(&sql, "pipe0"), 1, "got: {sql}");
    assert!(
        sql.contains(r#""pipe1" AS ( SELECT "pipe0"."id" AS "id" FROM "pipe0" )"#),
        "got: {sql}"
    );
    let sql =
        compile_flat("#t = #( #projects $id $#issues -> n )\n#cte0 = #( #issues $id )\n#t $n");
    assert_eq!(ctes_named(&sql, "cte0"), 1, "got: {sql}");
    // So do those of a constant's query.
    let sql = compile_flat(
        "@n = #( #projects #issues:>5 $%count )\n#cte0 = #( #issues $id )\n#cte0 $id $@n",
    );
    assert_eq!(ctes_named(&sql, "cte0"), 1, "got: {sql}");
}

#[test]
fn user_defined_tables_whose_names_differ_only_in_case_have_ctes_of_their_own() {
    // With strict identifier resolution, these are two tables. Their names would clash in
    // DuckDB, which compares names without regard to case.
    let sql =
        compile_strict("#a = #( #issues $id )\n#A = #( #issues $title )\n#a $id +++ #A $title");
    assert_eq!(ctes_named(&sql, "a"), 1, "got: {sql}");
    assert_eq!(ctes_named(&sql, "A_1"), 1, "got: {sql}");
    assert!(sql.contains(r#"FROM "A_1" AS "A""#), "got: {sql}");
}

#[test]
fn queries_in_definitions_do_not_see_the_definitions_outside_them() {
    // A constant from a query.
    let err = compile("@k = 5\n@c = #( #issues id:@k $id%max )\n#issues $@c").unwrap_err();
    assert_eq!(err, "Unknown variable `@k`.");
    let err = compile("@@f = @x => @x\n@c = #( #issues $id|f%max )\n#issues $@c").unwrap_err();
    assert_eq!(err, "Scalar function `f` does not exist.");
    let err = compile("#issues.a = id\n@c = #( #issues $a%max )\n#issues $@c").unwrap_err();
    assert_eq!(err, "Column `a` not found within table `issues`.");
    let err = compile("#t = #( #issues $id )\n@c = #( #t $%count )\n#issues $@c").unwrap_err();
    assert_eq!(err, "Base table `t` does not exist.");
    // A user-defined table.
    let err = compile("@k = 5\n#t = #( #issues id:@k $id )\n#t $id").unwrap_err();
    assert_eq!(err, "Unknown variable `@k`.");
    let err = compile("#issues.a = id\n#t = #( #issues $a )\n#t $a").unwrap_err();
    assert_eq!(err, "Column `a` not found within table `issues`.");
}

#[test]
fn queries_in_definitions_have_definitions_of_their_own() {
    // The inner `@k` is the one that counts within the `#( )`, and the outer one elsewhere.
    let sql =
        compile_flat("@k = 5\n@c = #(\n  @k = 6\n  #issues id:@k $id%max\n)\n#issues id:@k $@c");
    assert!(sql.contains(r#"WHERE "issues"."id" = 6)"#), "got: {sql}");
    assert!(sql.ends_with(r#"WHERE "issues"."id" = 5;"#), "got: {sql}");
}

#[test]
fn definitions_are_shared_by_every_query_of_a_union_and_stage_of_a_pipeline() {
    let sql = compile("@k = 7\n#issues $@k -> k +++ #projects $@k -> k").unwrap();
    assert_eq!(sql.matches("7 AS").count(), 2, "got: {sql}");
    let sql = compile("@k = 7\n#issues $id ~~~ id:@k $id").unwrap();
    assert!(sql.contains(r#""pipe0"."id" = 7"#), "got: {sql}");
}
