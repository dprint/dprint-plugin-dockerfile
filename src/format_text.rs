use dprint_core::configuration::resolve_new_line_kind;
use dprint_core::formatting::Arena;
use dprint_core::formatting::ArenaPool;
use dprint_core::formatting::PrintOptions;
use dprint_core::formatting::bumpalo::Bump;
use dprint_core::plugins::is_same_text;
use std::path::Path;

use crate::ast::Dockerfile;
use crate::configuration::Configuration;
use crate::error::FormatError;
use crate::generation::generate;

/// Formats the text, returning `None` when it's already formatted.
///
/// The arena the file is formatted in is taken from `arena_pool`, which keeps
/// its memory for the next format. Reuse the same pool between files, since
/// that's faster than allocating the memory again each time.
pub fn format_text(_file_path: &Path, text: &str, config: &Configuration, arena_pool: &ArenaPool) -> Result<Option<String>, FormatError> {
  let result = format_inner(text, config, arena_pool)?;
  if is_same_text(&result, text) { Ok(None) } else { Ok(Some(result)) }
}

fn format_inner(text: &str, config: &Configuration, arena_pool: &ArenaPool) -> Result<String, FormatError> {
  let text = strip_bom(text);
  // the parsed file and the print items share the arena
  let arena = arena_pool.create_arena();
  let file = parse_node(text, arena.bump())?;

  Ok(format_file(&arena, &file, text, config))
}

/// Formats the whole of an already parsed file.
pub(crate) fn format_file<'a>(arena: &'a Arena, file: &'a Dockerfile<'a>, text: &'a str, config: &'a Configuration) -> String {
  let print_items = generate(arena, file, text, config);
  dprint_core::formatting::print(print_items, config_to_print_options(text, config))
}

#[cfg(feature = "tracing")]
pub fn trace_file(_file_path: &Path, text: &str, config: &Configuration) -> dprint_core::formatting::TracingResult {
  let arena = Arena::new();
  let node = parse_node(text, arena.bump()).unwrap();
  let print_items = generate(&arena, &node, text, config);

  dprint_core::formatting::trace_printing(print_items, config_to_print_options(text, config))
}

pub(crate) fn parse_node<'a>(text: &'a str, bump: &'a Bump) -> Result<Dockerfile<'a>, FormatError> {
  Ok(Dockerfile::parse(text, bump)?)
}

pub(crate) fn strip_bom(text: &str) -> &str {
  text.strip_prefix("\u{FEFF}").unwrap_or(text)
}

pub(crate) fn config_to_print_options(text: &str, config: &Configuration) -> PrintOptions {
  PrintOptions {
    indent_width: 1,
    max_width: config.line_width,
    use_tabs: false,
    new_line_text: resolve_new_line_kind(text, config.new_line_kind),
    // the formatted text is usually about as long as the text
    output_capacity: text.len() + text.len() / 16,
  }
}

#[cfg(test)]
mod test {
  use super::*;

  #[test]
  fn strips_bom() {
    for input_text in ["\u{FEFF}FROM example:12.16.1\n", "\u{FEFF}FROM    example:12.16.1\n"] {
      let text = format_text(
        &std::path::PathBuf::from("test.dockerfile"),
        input_text,
        &crate::configuration::ConfigurationBuilder::new().build(),
        &ArenaPool::new(),
      )
      .unwrap()
      .unwrap();
      assert_eq!(text, "FROM example:12.16.1\n");
    }
  }

  #[test]
  fn indents_stages_with_carriage_returns() {
    // a `\r` is never part of the indentation and never reaches the dedent
    let text = format_with(
      "FROM alpine\r\n    RUN foo \\\r\n      bar\r\n",
      crate::configuration::ConfigurationBuilder::new().indent_stages(true),
    );
    assert_eq!(text, "FROM alpine\n  RUN foo \\\n    bar\n");
  }

  #[test]
  fn indent_width_of_zero_does_not_indent_stages() {
    let text = format_with(
      "FROM alpine\nRUN echo hi\n",
      crate::configuration::ConfigurationBuilder::new().indent_stages(true).indent_width(0),
    );
    assert_eq!(text, "FROM alpine\nRUN echo hi\n");
  }

  #[test]
  fn huge_indent_width_is_capped_instead_of_overflowing_the_printer() {
    // the printer stores its indent level in a `u8`, so the width is capped
    let text = format_with(
      "FROM alpine\nENV A=1 \\\n  B=2\n",
      crate::configuration::ConfigurationBuilder::new().indent_stages(true).indent_width(255),
    );
    let indent = " ".repeat(200);
    assert_eq!(text, format!("FROM alpine\n{0}ENV A=1 \\\n{0}    B=2\n", indent));
  }

  #[test]
  fn removes_whitespace_after_env_value_in_space_separated_form() {
    // the spec files can't express this well since editors strip trailing whitespace
    let mut builder = crate::configuration::ConfigurationBuilder::new();
    assert_eq!(format_with("ENV PATH /usr/local/bin:$PATH \n", &mut builder), "ENV PATH=/usr/local/bin:$PATH\n");
    assert_eq!(format_with("ENV NAME John Doe \t\n", &mut builder), "ENV NAME=\"John Doe\"\n");
    assert_eq!(format_with("ENV A b \\\n    c  \n", &mut builder), "ENV A=\"b \\\n    c\"\n");
    assert_eq!(format_with("ENV A b c  \\\n\t\\\n", &mut builder), "ENV A=\"b c\"\n");
    assert_eq!(format_with("ENV A b c\u{a0}\n", &mut builder), "ENV A=\"b c\"\n");
    // a tab splits an unquoted value too, so a value with one is still quoted
    assert_eq!(format_with("ENV A b\tc \n", &mut builder), "ENV A=\"b\tc\"\n");
    assert_eq!(format_with("ENV A b\\\n\tc \n", &mut builder), "ENV A=\"b\\\n\tc\"\n");
  }

  #[test]
  fn keeps_escaped_escape_character_at_end_of_file() {
    // the spec files can't express this since they end the text with a newline
    let mut builder = crate::configuration::ConfigurationBuilder::new();
    assert_eq!(format_with("COPY a C:\\\\dir\\\\", &mut builder), "COPY a C:\\\\dir\\\\\n");
    assert_eq!(format_with("RUN echo a\\\\", &mut builder), "RUN echo a\\\\\n");
  }

  #[test]
  fn keeps_whitespace_after_escape_character_of_instruction_it_cant_parse() {
    // BuildKit only allows spaces and tabs after the escape character of a line
    // continuation, so a form feed ends the instruction instead, and removing it
    // would make the next instruction part of this one
    let mut builder = crate::configuration::ConfigurationBuilder::new();
    assert_eq!(format_with("ENV A=\"x\"y \\\u{c}\nRUN   b\n", &mut builder), "ENV A=\"x\"y \\\u{c}\nRUN b\n");
  }

  /// Formats the text, resolving the "already formatted" result to the input.
  fn format_with(text: &str, builder: &mut crate::configuration::ConfigurationBuilder) -> String {
    format_text(&std::path::PathBuf::from("Dockerfile"), text, &builder.build(), &ArenaPool::new())
      .unwrap()
      .unwrap_or_else(|| text.to_string())
  }

  #[test]
  fn comment_with_interior_tab_does_not_panic() {
    // a tab inside a comment must be emitted as a tab signal, not a raw tab
    // that the printer rejects
    let result = format_text(
      &std::path::PathBuf::from("Dockerfile"),
      "# a\tb\nFROM x\n",
      &crate::configuration::ConfigurationBuilder::new().build(),
      &ArenaPool::new(),
    );
    assert!(result.is_ok());
  }
}
