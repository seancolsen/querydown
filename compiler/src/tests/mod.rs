mod aggregated_expressions;
mod analysis;
mod codemod_annotations;
mod codemod_corpus;
mod codemod_remove;
mod codemod_rename;
mod corpus;
pub(crate) mod corpus_loader;
#[cfg(feature = "db-tests")]
mod db_corpus;
#[cfg(feature = "db-tests")]
mod db_functions;
#[cfg(feature = "db-tests")]
mod db_introspection;
#[cfg(feature = "db-tests")]
mod db_negation;
#[cfg(feature = "db-tests")]
mod db_regex_flags;
mod default_text_search;
mod definitions;
mod determinism;
pub(crate) mod docs_examples;
mod equality_operators;
mod error_robustness;
mod errors;
mod grouping;
mod introspection;
mod linked_record_comparison;
mod print_round_trip;
mod result_column_nesting;
mod schemas;
mod scoped_comparison;
mod scoped_sorting;
mod string_literals;
mod test_utils;
mod trace;

pub use test_utils::get_test_resource;
#[cfg(feature = "db-tests")]
pub use test_utils::get_test_resource_path;
