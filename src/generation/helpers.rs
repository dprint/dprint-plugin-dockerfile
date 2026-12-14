use dprint_core::formatting::bumpalo::Bump;
use dprint_core::formatting::bumpalo::collections::Vec as BumpVec;

use crate::ast::*;

macro_rules! create_node_ref {
  ($($variant_name:ident($node_name:ident),)*) => {
    #[derive(Clone)]
    pub enum Node<'a> {
      /// our own created comment
      OwnedComment(SpannedComment<'a>),
      /// an instruction that couldn't be parsed, kept as it was written
      Unknown(&'a SpannedString<'a>),
      $(
        $variant_name(&'a $node_name<'a>),
      )*
    }

    $(
      impl<'a> From<&'a $node_name<'a>> for Node<'a> {
        fn from(instruction: &'a $node_name<'a>) -> Node<'a> {
          Node::$variant_name(instruction)
        }
      }
    )*
  }
}

create_node_ref!(
  Arg(ArgInstruction),
  Cmd(CmdInstruction),
  Copy(CopyInstruction),
  CopyFlag(CopyFlag),
  From(FromInstruction),
  FromFlag(FromFlag),
  Label(LabelInstruction),
  LabelLabel(Label),
  Run(RunInstruction),
  Entrypoint(EntrypointInstruction),
  Env(EnvInstruction),
  EnvVar(EnvVar),
  Shell(ShellInstruction),
  Onbuild(OnbuildInstruction),
  Healthcheck(HealthcheckInstruction),
  Heredoc(HeredocInstruction),
  Misc(MiscInstruction),
  String(SpannedString),
  BreakableString(BreakableString),
  StringArray(StringArray),
  Comment(SpannedComment),
);

// nodes are kept in the arena, which never runs destructors
const _: () = assert!(!std::mem::needs_drop::<Node<'static>>());

impl Node<'_> {
  pub fn span(&self) -> Span {
    use Node::*;
    match self {
      From(node) => node.span,
      FromFlag(node) => node.span,
      Arg(node) => node.span,
      Label(node) => node.span,
      LabelLabel(node) => node.span,
      Run(node) => node.span,
      Entrypoint(node) => node.span,
      Cmd(node) => node.span,
      Copy(node) => node.span,
      CopyFlag(node) => node.span,
      Env(node) => node.span,
      EnvVar(node) => node.span,
      Shell(node) => node.span,
      Onbuild(node) => node.span,
      Healthcheck(node) => node.span,
      Heredoc(node) => node.span,
      Misc(node) => node.span,
      String(node) => node.span,
      BreakableString(node) => node.span,
      StringArray(node) => node.span,
      Comment(node) => node.span,
      OwnedComment(node) => node.span,
      Unknown(node) => node.span,
    }
  }

  pub fn is_comment(&self) -> bool {
    matches!(self, Node::Comment(_) | Node::OwnedComment(_))
  }

  pub fn is_from(&self) -> bool {
    matches!(self, Node::From(_))
  }
}

/// Interleaves the given nodes with the comments found in the text between
/// them. When `include_leading` is false, comments appearing before the first
/// node are skipped so they don't end up on the instruction's prefix line; the
/// formatter's safety net recovers those onto their own lines instead. The
/// top-level call uses `true` so file-leading comments are kept.
pub fn nodes_with_comments<'a>(
  bump: &'a Bump,
  text: &'a str,
  start_pos: usize,
  end_pos: usize,
  include_leading: bool,
  nodes: impl Iterator<Item = Node<'a>>,
) -> BumpVec<'a, Node<'a>> {
  // at least one for each node, along with the comments between them
  let mut result = BumpVec::with_capacity_in(nodes.size_hint().0, bump);
  let mut last_pos = start_pos;
  let mut is_first = true;
  for node in nodes {
    if !is_first || include_leading {
      let text = &text[last_pos..node.span().start];
      for comment in parse_comments(bump, text, last_pos) {
        result.push(Node::OwnedComment(comment));
      }
    }
    let node_end = node.span().end;
    result.push(node);
    last_pos = node_end;
    is_first = false;
  }
  let text = &text[last_pos..end_pos];
  for comment in parse_comments(bump, text, last_pos) {
    result.push(Node::OwnedComment(comment));
  }
  result
}

pub fn parse_comments<'a>(bump: &'a Bump, text: &'a str, offset: usize) -> BumpVec<'a, SpannedComment<'a>> {
  let mut comments = BumpVec::new_in(bump);
  let bytes = text.as_bytes();
  // the end of the last comment, since a `#` within a comment doesn't start another
  let mut last_end = 0;
  // most text has few `#`s, so jump between them instead of going through the text char by char
  for start_index in memchr::memchr_iter(b'#', bytes) {
    if start_index < last_end {
      continue;
    }
    // a comment starts the line, though leading whitespace is supported but discouraged
    let line_start = memchr::memrchr(b'\n', &bytes[..start_index]).map(|i| i + 1).unwrap_or(0);
    if !text[line_start..start_index].chars().all(char::is_whitespace) {
      continue;
    }
    let end_index = memchr::memchr(b'\n', &bytes[start_index..]).map(|i| start_index + i).unwrap_or(text.len());
    comments.push(SpannedComment {
      span: Span::new(offset + start_index, offset + end_index),
      content: &text[start_index..end_index],
    });
    last_end = end_index;
  }

  comments
}

impl<'a> From<&'a Instruction<'a>> for Node<'a> {
  fn from(instruction: &'a Instruction<'a>) -> Node<'a> {
    use Instruction::*;
    match instruction {
      From(node) => node.into(),
      Arg(node) => node.into(),
      Label(node) => node.into(),
      Run(node) => node.into(),
      Entrypoint(node) => node.into(),
      Cmd(node) => node.into(),
      Copy(node) => node.into(),
      Env(node) => node.into(),
      Shell(node) => node.into(),
      Onbuild(node) => node.into(),
      Healthcheck(node) => node.into(),
      Heredoc(node) => node.into(),
      Misc(node) => node.into(),
      Unknown(node) => Node::Unknown(node),
    }
  }
}

impl<'a> From<&'a BreakableStringComponent<'a>> for Node<'a> {
  fn from(component: &'a BreakableStringComponent<'a>) -> Node<'a> {
    use BreakableStringComponent::*;
    match component {
      String(node) => node.into(),
      Comment(node) => node.into(),
    }
  }
}

#[cfg(test)]
mod test {
  use super::*;

  #[test]
  fn parses_comments_that_start_lines() {
    let bump = Bump::new();
    let text = "  # a # b\r\nRUN x # c\n\u{3000}#d\n#\n${A#b}\n\t# e";
    let comments = parse_comments(&bump, text, 10);
    let found = comments.iter().map(|c| (c.span.start, c.span.end, c.content)).collect::<Vec<_>>();
    assert_eq!(found, vec![(12, 20, "# a # b\r"), (34, 36, "#d"), (37, 38, "#"), (47, 50, "# e")]);
  }
}
