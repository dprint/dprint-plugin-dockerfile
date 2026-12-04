use dprint_core::configuration::resolve_new_line_kind;
use dprint_core::formatting::Arena;
use dprint_core::formatting::ArenaPool;
use dprint_core::formatting::PrintOptions;
use dprint_core::formatting::bumpalo::Bump;
use std::path::Path;

use crate::ast::Dockerfile;
use crate::configuration::Configuration;
use crate::error::FormatError;
use crate::generation::generate;

pub fn format_text(file_path: &Path, text: &str, config: &Configuration) -> Result<Option<String>, FormatError> {
  format_text_with_arena_pool(file_path, text, config, None)
}

/// Formats the text, creating the arena from the pool when one is provided so
/// its memory is reused between formats.
pub(crate) fn format_text_with_arena_pool(
  _file_path: &Path,
  text: &str,
  config: &Configuration,
  arena_pool: Option<&ArenaPool>,
) -> Result<Option<String>, FormatError> {
  let result = format_inner(text, config, arena_pool)?;
  if is_same_text(&result, text) { Ok(None) } else { Ok(Some(result)) }
}

fn format_inner(text: &str, config: &Configuration, arena_pool: Option<&ArenaPool>) -> Result<String, FormatError> {
  let text = strip_bom(text);
  // the parsed file and the print items share the arena
  let arena = create_arena(arena_pool);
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

pub(crate) fn create_arena(arena_pool: Option<&ArenaPool>) -> Arena {
  match arena_pool {
    Some(arena_pool) => arena_pool.create_arena(),
    None => Arena::new(),
  }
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

/// Whether the formatted text is the same as the text, which it usually is since most files are
/// already formatted (and dprint formats its output again to check it's stable).
pub(crate) fn is_same_text(formatted: &str, text: &str) -> bool {
  if cfg!(target_arch = "wasm32") {
    // comparing slices calls `memcmp`, which compares a byte at a time in wasm
    is_same_by_chunks(formatted.as_bytes(), text.as_bytes())
  } else {
    formatted == text
  }
}

/// Whether the bytes are the same, comparing them 16 at a time, since arrays of a known size are
/// compared many bytes at a time.
fn is_same_by_chunks(a: &[u8], b: &[u8]) -> bool {
  if a.len() != b.len() {
    return false;
  }
  let (a_chunks, a_rest) = a.as_chunks::<16>();
  let (b_chunks, b_rest) = b.as_chunks::<16>();
  a_chunks.iter().zip(b_chunks).all(|(a_chunk, b_chunk)| a_chunk == b_chunk) && a_rest == b_rest
}

#[cfg(test)]
mod test {
  use super::*;

  #[test]
  fn compares_by_chunks_like_comparing_slices() {
    let text = (0..100u8).collect::<Vec<_>>();
    for len in 0..text.len() {
      let a = &text[..len];
      assert!(is_same_by_chunks(a, a));
      assert!(!is_same_by_chunks(a, &text[..len + 1]));
      // a difference at every position, so it's in a chunk and in the remainder
      for at in 0..len {
        let mut b = a.to_vec();
        b[at] ^= 1;
        assert!(!is_same_by_chunks(a, &b), "{len} {at}");
      }
    }
  }

  #[test]
  fn strips_bom() {
    for input_text in ["\u{FEFF}FROM example:12.16.1\n", "\u{FEFF}FROM    example:12.16.1\n"] {
      let text = format_text(
        &std::path::PathBuf::from("test.dockerfile"),
        input_text,
        &crate::configuration::ConfigurationBuilder::new().build(),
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

  /// Formats the text, resolving the "already formatted" result to the input.
  fn format_with(text: &str, builder: &mut crate::configuration::ConfigurationBuilder) -> String {
    format_text(&std::path::PathBuf::from("Dockerfile"), text, &builder.build())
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
    );
    assert!(result.is_ok());
  }
}
