use dprint_core::formatting::bumpalo::collections::Vec as BumpVec;
use dprint_core::formatting::ir_helpers::SingleLineOptions;
use dprint_core::formatting::ir_helpers::gen_from_raw_string;
use dprint_core::formatting::*;
use dprint_core_macros::sc;
use std::ops::Range;

use super::context::Context;
use super::helpers::*;
use crate::ast::*;
use crate::configuration::Configuration;

pub fn generate<'a>(arena: &'a Arena, file: &'a Dockerfile<'a>, text: &'a str, config: &'a Configuration) -> PrintItems<'a> {
  let nodes = top_level_nodes(arena, file, text);
  let mut items = generate_nodes(arena, nodes, 0..nodes.len(), file, text, config);
  if !nodes.is_empty() {
    items.push_signal(Signal::NewLine);
  }
  items
}

/// The instructions of the file along with the comments between them.
pub fn top_level_nodes<'a>(arena: &'a Arena, file: &'a Dockerfile<'a>, text: &'a str) -> &'a [Node<'a>] {
  nodes_with_comments(arena.bump(), text, 0, text.len(), true, file.instructions.iter().map(|i| i.into())).into_bump_slice()
}

/// Generates the top-level nodes at the provided indexes as they're written
/// when formatting the whole file, without a newline after the last one.
pub fn generate_nodes<'a>(
  arena: &'a Arena,
  nodes: &[Node<'a>],
  indexes: Range<usize>,
  file: &'a Dockerfile<'a>,
  text: &'a str,
  config: &'a Configuration,
) -> PrintItems<'a> {
  let mut context = Context::new(arena, text, file, config);
  let mut items = PrintItems::new(context.arena);
  let is_stage_body = resolve_stage_bodies(nodes, text, config);
  let stage_indent_width = stage_indent_width(config);

  for i in indexes.clone() {
    let node = &nodes[i];
    // a continuation line keeps the indentation it had in the source, so when
    // indenting stages moves the instruction, strip the instruction's own
    // indentation from it and let the printer add back the indentation of
    // where the instruction now sits
    context.dedent_width = if config.indent_stages {
      line_indent_width(file, node.span().start)
    } else {
      0
    };
    let node_items = gen_node(node.clone(), &mut context);
    // safety net: never drop a comment. some instructions discard comments that
    // follow a line continuation (the parser's arg_ws consumes them); recover
    // any that weren't emitted and place them just before the instruction.
    let mut instruction_items = recover_dropped_comments(node, &mut context);
    instruction_items.extend(node_items);
    if is_stage_body[i] {
      instruction_items = ir_helpers::with_indent_times(instruction_items, stage_indent_width);
    }
    items.extend(instruction_items);
    if i + 1 < indexes.end {
      items.push_signal(Signal::NewLine);
      if has_blank_line_between(node, &nodes[i + 1], text) {
        items.push_signal(Signal::NewLine);
      }
    }
  }

  items
}

/// Determines which top-level nodes make up the body of a build stage and so
/// get indented when `indentStages` is enabled. That's everything following a
/// `FROM` instruction except the comments directly above the next stage, which
/// stay at the outer level with the `FROM` they document.
fn resolve_stage_bodies(nodes: &[Node], text: &str, config: &Configuration) -> Vec<bool> {
  let mut is_stage_body = vec![false; nodes.len()];
  if !config.indent_stages {
    return is_stage_body;
  }

  // everything after a `FROM` belongs to that stage
  let mut is_in_stage = false;
  for (i, node) in nodes.iter().enumerate() {
    if node.is_from() {
      is_in_stage = true;
    } else {
      is_stage_body[i] = is_in_stage;
    }
  }

  // ...except the run of comments written directly above the next `FROM`,
  // which document it and stay at the outer level with it
  for i in 0..nodes.len() {
    if nodes[i].is_from() {
      for j in (0..i).rev() {
        if !nodes[j].is_comment() || has_blank_line_between(&nodes[j], &nodes[j + 1], text) {
          break;
        }
        is_stage_body[j] = false;
      }
    }
  }

  is_stage_body
}

fn has_blank_line_between(node: &Node, next_node: &Node, text: &str) -> bool {
  let text_between = &text[node.span().end..next_node.span().start];
  memchr::memchr_iter(b'\n', text_between.as_bytes()).nth(1).is_some()
}

/// The number of spaces a stage's instructions are indented by. The printer
/// counts indentation in levels of a single space (see the print options) and
/// stores the level in a `u8`, so this is capped well below that limit to leave
/// room for the alignment indentation used within an instruction.
fn stage_indent_width(config: &Configuration) -> u32 {
  const MAX_LEVELS: u32 = 200;
  (config.indent_width as u32).min(MAX_LEVELS)
}

/// The width of the indentation of the line the given position is on.
fn line_indent_width(file: &Dockerfile, pos: usize) -> usize {
  let line_start = file.line_start(file.line_index(pos));
  file.content[line_start..pos].bytes().take_while(|b| matches!(b, b' ' | b'\t')).count()
}

fn gen_node<'a>(node: Node<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);

  context.set_current_node(node.clone());
  items.extend(match node {
    Node::Arg(node) => gen_arg_instruction(node, context),
    Node::Cmd(node) => gen_cmd_instruction(node, context),
    Node::Copy(node) => gen_copy_instruction(node, context),
    Node::Entrypoint(node) => gen_entrypoint_instruction(node, context),
    Node::Env(node) => gen_env_instruction(node, context),
    Node::EnvVar(node) => gen_env_var(node, context),
    Node::From(node) => gen_from_instruction(node, context),
    Node::FromFlag(node) => gen_from_flag(node, context),
    Node::Label(node) => gen_label_instruction(node, context),
    Node::LabelLabel(node) => gen_label(node, context),
    Node::Misc(node) => gen_misc_instruction(node, context),
    Node::Shell(node) => gen_shell_instruction(node, context),
    Node::Onbuild(node) => gen_onbuild_instruction(node, context),
    Node::Healthcheck(node) => gen_healthcheck_instruction(node, context),
    Node::Heredoc(node) => gen_heredoc_instruction(node, context),
    Node::Run(node) => gen_run_instruction(node, context),
    Node::StringArray(node) => gen_string_array(node, context),
    Node::String(node) => gen_string(node, context),
    Node::BreakableString(node) => gen_breakable_string(node, context),
    Node::CopyFlag(node) => gen_copy_flag(node, context),
    Node::OwnedComment(node) => gen_comment(&node, context),
    Node::Comment(node) => gen_comment(node, context),
    Node::Unknown(node) => gen_unknown_instruction(node, context),
  });
  context.pop_current_node();
  items
}

fn gen_arg_instruction<'a>(node: &'a ArgInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);

  items.push_sc(sc!("ARG "));
  items.extend(gen_node((&node.name).into(), context));

  if let Some(value) = &node.value {
    items.push_sc(sc!("="));
    items.extend(gen_node(value.into(), context));
  }

  items
}

fn gen_cmd_instruction<'a>(node: &'a CmdInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("CMD "));
  items.extend(match &node.expr {
    ShellOrExecExpr::Exec(node) => gen_node(node.into(), context),
    ShellOrExecExpr::Shell(node) => gen_node(node.into(), context),
  });
  items
}

fn gen_copy_instruction<'a>(node: &'a CopyInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  let prefix = sc!("COPY ");
  items.push_sc(prefix);

  match &node.args {
    CopyArgs::Exec(array) => {
      for flag in node.flags {
        items.extend(gen_node(flag.into(), context));
        items.push_sc(sc!(" "));
      }
      items.extend(gen_node(array.into(), context));
    }
    CopyArgs::Paths { sources, destination } => {
      let value_nodes = node
        .flags
        .iter()
        .map(|flag| flag.into())
        .chain(sources.iter().map(|source| source.into()))
        .chain(std::iter::once(destination.into()));
      let nodes = context.gen_nodes_with_comments(node.span.start, node.span.end, false, value_nodes);

      if nodes.iter().any(|node| node.is_comment()) {
        // preserve comments by breaking onto multiple lines, aligned with the arguments
        items.extend(gen_multi_line_items(nodes, prefix.text.chars().count() as u32, context));
      } else {
        // keep everything on a single line
        for (i, node) in nodes.into_iter().enumerate() {
          if i > 0 {
            items.push_sc(sc!(" "));
          }
          items.extend(gen_node(node, context));
        }
      }
    }
  }
  items
}

fn gen_entrypoint_instruction<'a>(node: &'a EntrypointInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("ENTRYPOINT "));
  items.extend(match &node.expr {
    ShellOrExecExpr::Exec(node) => gen_node(node.into(), context),
    ShellOrExecExpr::Shell(node) => gen_node(node.into(), context),
  });
  items
}

fn gen_env_instruction<'a>(node: &'a EnvInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  let nodes = context.gen_nodes_with_comments(node.span.start, node.span.end, false, node.vars.iter().map(|i| i.into()));
  let prefix = sc!("ENV ");
  items.push_sc(prefix);
  items.extend(gen_multi_line_items(nodes, prefix.text.chars().count() as u32, context));
  items
}

fn gen_env_var<'a>(node: &'a EnvVar<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.extend(gen_node((&node.key).into(), context));
  // a value containing a space or tab is written as one double-quoted string
  // (unquoted, either would split it). that's done from the value as written,
  // since its quotes and escapes decide what it means, so `'$HOME x'` has to
  // become `"\$HOME x"` and not `"$HOME x"`
  if let [BreakableStringComponent::String(_)] = node.value.components {
    let raw = context.span_text(&node.value.span);
    if raw.contains([' ', '\t']) {
      if let Some(text) = double_quote_env_value(context.arena, raw, context.escape()) {
        items.push_sc(sc!("="));
        items.extend(gen_text(context.arena, text));
        return items;
      }
      // otherwise keep the value as it was written
      let is_pair = context.span_text(&Span::new(node.key.span.end, node.value.span.start)) == "=";
      items.push_sc(if is_pair { sc!("=") } else { sc!(" ") });
      items.extend(gen_text(context.arena, raw));
      return items;
    }
  }
  items.push_sc(sc!("="));
  items.extend(gen_node((&node.value).into(), context));
  items
}

fn gen_from_instruction<'a>(node: &'a FromInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("FROM "));
  for flag in node.flags {
    items.extend(gen_node(flag.into(), context));
    items.push_sc(sc!(" "));
  }
  items.extend(gen_node((&node.image).into(), context));
  if let Some(alias) = &node.alias {
    items.push_sc(sc!(" AS "));
    items.extend(gen_node(alias.into(), context));
  }
  items
}

fn gen_from_flag<'a>(node: &'a FromFlag<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("--"));
  items.extend(gen_node((&node.name).into(), context));
  items.push_sc(sc!("="));
  items.extend(gen_node((&node.value).into(), context));
  items
}

fn gen_label_instruction<'a>(node: &'a LabelInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  let prefix = sc!("LABEL ");
  items.push_sc(prefix);
  // route through gen_nodes_with_comments so comments between labels are kept
  let nodes = context.gen_nodes_with_comments(node.span.start, node.span.end, false, node.labels.iter().map(|l| l.into()));
  items.extend(gen_multi_line_items(nodes, prefix.text.chars().count() as u32, context));
  items
}

fn gen_label<'a>(node: &'a Label<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.extend(gen_node((&node.name).into(), context));
  items.push_sc(sc!("="));
  items.extend(gen_node((&node.value).into(), context));
  items
}

fn gen_multi_line_items<'a>(nodes: BumpVec<'a, Node<'a>>, indent_width: u32, context: &mut Context<'a>) -> PrintItems<'a> {
  let count = nodes.len();
  let dockerfile = context.dockerfile;
  let line_index = move |node: &Node| dockerfile.line_index(node.span().start);
  // comments always force new lines; otherwise a break the author wrote after
  // the first value is kept unless `preferSingleLine` asks to collapse it
  let force_use_new_lines = count > 1 && {
    let has_comment = nodes.iter().any(|node| node.is_comment());
    let author_broke_line = line_index(&nodes[0]) < line_index(&nodes[1]);
    has_comment || (author_broke_line && !context.config.prefer_single_line)
  };
  let space_continuation = space_continuation(context.escape());
  let arena = context.arena;

  ir_helpers::gen_separated_values(
    move |is_multiline| {
      let is_multiline = *is_multiline;
      nodes.into_iter().enumerate().map(move |(i, node)| {
        let line_index = line_index(&node);
        let is_comment = node.is_comment();
        let mut node_items = gen_node(node, context);
        if i < count - 1 && !is_comment {
          node_items.push_condition(conditions::if_true("endLineText", is_multiline.create_resolver(arena), {
            let mut items = PrintItems::new(arena);
            items.push_sc(space_continuation);
            items
          }));
        }

        ir_helpers::GeneratedValue {
          items: if i > 0 {
            ir_helpers::with_indent_times(node_items, indent_width)
          } else {
            node_items
          },
          lines_span: Some(ir_helpers::LinesSpan {
            start_line: line_index,
            end_line: line_index,
          }),
          allow_inline_multi_line: false,
          allow_inline_single_line: false,
          is_known_multi_line: false,
        }
      })
    },
    ir_helpers::GenSeparatedValuesOptions {
      prefer_hanging: false,
      force_use_new_lines,
      max_blank_lines: 0,
      single_line_options: SingleLineOptions {
        space_at_start: false,
        space_at_end: false,
        separator: Signal::SpaceOrNewLine.into_print_items(arena),
      },
      indent_width: 0_u8,
      multi_line_options: ir_helpers::MultiLineOptions::same_line_no_indent(),
      force_possible_newline_at_start: false,
    },
  )
  .items
}

fn gen_misc_instruction<'a>(node: &'a MiscInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.extend(gen_node((&node.instruction).into(), context));
  items.push_sc(sc!(" "));
  items.extend(gen_node((&node.arguments).into(), context));
  items
}

fn gen_run_instruction<'a>(node: &'a RunInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);

  items.push_sc(sc!("RUN "));
  items.extend(match &node.expr {
    ShellOrExecExpr::Exec(node) => gen_node(node.into(), context),
    ShellOrExecExpr::Shell(node) => gen_node(node.into(), context),
  });

  items
}

fn gen_shell_instruction<'a>(node: &'a ShellInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("SHELL "));
  items.extend(match &node.expr {
    ShellOrExecExpr::Exec(node) => gen_node(node.into(), context),
    ShellOrExecExpr::Shell(node) => gen_node(node.into(), context),
  });
  items
}

fn gen_onbuild_instruction<'a>(node: &'a OnbuildInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("ONBUILD "));
  items.extend(gen_node(node.instruction.into(), context));
  items
}

/// The indentation of a `HEALTHCHECK` command continued onto its own line,
/// matching the style shown in Docker's documentation.
const HEALTHCHECK_CONTINUATION_INDENT: u32 = 2;

fn gen_healthcheck_instruction<'a>(node: &'a HealthcheckInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("HEALTHCHECK"));

  // the options render inline as the group's first value, each with a leading
  // space so they separate from the keyword (an empty value when there are none)
  let mut flags_items = PrintItems::new(context.arena);
  for flag in node.flags {
    flags_items.push_sc(sc!(" --"));
    flags_items.extend(gen_node((&flag.name).into(), context));
    flags_items.push_sc(sc!("="));
    flags_items.extend(gen_node((&flag.value).into(), context));
  }
  let command_items = match &node.cmd {
    Some(instruction) => gen_node((*instruction).into(), context),
    None => {
      let mut none = PrintItems::new(context.arena);
      none.push_sc(sc!("NONE"));
      none
    }
  };

  // group the options and the nested command so they sit on one line when they
  // fit under the line width and otherwise break onto an aligned continuation
  // line (#29). a break the author already wrote forces the multi-line form, as
  // does `healthcheckCmdNewLine` when there's a command preceded by options.
  let first_line = context.dockerfile.line_index(node.span.start);
  let command_span = node.cmd.as_ref().map(|c| c.span()).unwrap_or(node.span);
  let command_line = context.dockerfile.line_index(command_span.start);
  let proactive_split = context.config.healthcheck_cmd_new_line && node.cmd.is_some() && !node.flags.is_empty();
  let force_use_new_lines = command_line > first_line || proactive_split;
  items.extend(gen_grouped_values(
    vec![(flags_items, first_line), (command_items, command_line)],
    HEALTHCHECK_CONTINUATION_INDENT,
    force_use_new_lines,
    context,
  ));
  items
}

/// Groups pre-rendered values so they sit on one line when they fit under the
/// line width and otherwise break onto indented continuation lines. Mirrors
/// [`gen_multi_line_items`] but takes already-generated items rather than nodes.
fn gen_grouped_values<'a>(values: Vec<(PrintItems<'a>, usize)>, indent_width: u32, force_use_new_lines: bool, context: &Context<'a>) -> PrintItems<'a> {
  let count = values.len();
  let space_continuation = space_continuation(context.escape());
  let arena = context.arena;
  let indent_text = bumpalo::collections::String::from_iter_in(std::iter::repeat_n(' ', indent_width as usize), arena.bump()).into_bump_str();
  ir_helpers::gen_separated_values(
    |is_multiline| {
      values
        .into_iter()
        .enumerate()
        .map(|(i, (value_items, line_index))| {
          let mut items = PrintItems::new(arena);
          // indent a continued value with literal spaces rather than a dprint
          // indent level: a level would also re-indent any newline inside the
          // value (e.g. a CMD that itself continues) on every format pass
          if i > 0 {
            items.push_condition(conditions::if_true(
              "continuationIndent",
              is_multiline.create_resolver(arena),
              gen_from_raw_string(arena, indent_text),
            ));
          }
          items.extend(value_items);
          if i < count - 1 {
            items.push_condition(conditions::if_true("endLineText", is_multiline.create_resolver(arena), {
              let mut tail = PrintItems::new(arena);
              tail.push_sc(space_continuation);
              tail
            }));
          }
          ir_helpers::GeneratedValue {
            items,
            lines_span: Some(ir_helpers::LinesSpan {
              start_line: line_index,
              end_line: line_index,
            }),
            allow_inline_multi_line: false,
            allow_inline_single_line: false,
            is_known_multi_line: false,
          }
        })
        .collect::<Vec<_>>()
    },
    ir_helpers::GenSeparatedValuesOptions {
      prefer_hanging: false,
      force_use_new_lines,
      max_blank_lines: 0,
      single_line_options: SingleLineOptions {
        space_at_start: false,
        space_at_end: false,
        separator: Signal::SpaceOrNewLine.into_print_items(arena),
      },
      indent_width: 0_u8,
      multi_line_options: ir_helpers::MultiLineOptions::same_line_no_indent(),
      force_possible_newline_at_start: false,
    },
  )
  .items
}

fn gen_unknown_instruction<'a>(node: &'a SpannedString<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  let mut lines = node.content.lines();
  if let Some(first_line) = lines.next() {
    items.extend(gen_text(context.arena, first_line.trim_end_matches([' ', '\t'])));
  }
  // the lines that continue it are written as they were rather than indented
  // like the first, since their whitespace may be part of a value (ex. in a
  // quote)
  let mut is_ignoring_indent = false;
  for line in lines {
    if !is_ignoring_indent {
      items.push_signal(Signal::StartIgnoringIndent);
      is_ignoring_indent = true;
    }
    items.push_signal(Signal::NewLine);
    items.extend(gen_text(context.arena, line.trim_end_matches([' ', '\t'])));
  }
  if is_ignoring_indent {
    items.push_signal(Signal::FinishIgnoringIndent);
  }
  items
}

fn gen_heredoc_instruction<'a>(node: &'a HeredocInstruction<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  // the first line is a normal instruction and is formatted as such
  items.extend(gen_node(node.instruction.into(), context));
  // the heredoc body and its closing delimiter(s) are preserved verbatim: the
  // delimiter only closes the heredoc when it matches exactly, so the printer
  // must never indent these lines (`gen_from_raw_string` only ignores the
  // indentation itself when the text spans multiple lines)
  items.push_signal(Signal::NewLine);
  items.push_signal(Signal::StartIgnoringIndent);
  items.extend(gen_from_raw_string(context.arena, node.body));
  items.push_signal(Signal::FinishIgnoringIndent);
  items
}

fn gen_string_array<'a>(node: &'a StringArray<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("["));
  for (i, element) in node.elements.iter().enumerate() {
    items.extend(gen_node(element.into(), context));
    if i < node.elements.len() - 1 {
      items.push_sc(sc!(", "));
    }
  }
  items.push_sc(sc!("]"));
  items
}

/// The line-continuation marker for the file's escape character.
fn continuation(escape: char) -> &'static StringContainer<'static> {
  if escape == '`' { sc!("`") } else { sc!("\\") }
}

/// The line-continuation marker preceded by a separating space.
fn space_continuation(escape: char) -> &'static StringContainer<'static> {
  if escape == '`' { sc!(" `") } else { sc!(" \\") }
}

fn gen_breakable_string<'a>(node: &'a BreakableString<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  let is_parent_env_var = matches!(context.parent(), Some(Node::EnvVar(_)));
  let span_text = context.span_text(&node.span);
  let use_quotes = is_parent_env_var && span_text.contains([' ', '\t']);
  let previous_gen_string_content = context.gen_string_content;
  context.gen_string_content = use_quotes;

  // collapse runs of insignificant whitespace in shell commands (#8), but not
  // in the quoted env-var form (which preserves its content verbatim)
  let is_shell_command = matches!(context.parent(), Some(Node::Run(_) | Node::Cmd(_) | Node::Entrypoint(_)));
  let previous_collapse = context.collapse_shell_ws;
  let previous_quote = context.shell_quote;
  context.collapse_shell_ws = is_shell_command && !use_quotes;
  context.shell_quote = None;
  let continuation = continuation(context.escape());
  let space_continuation = space_continuation(context.escape());

  if use_quotes {
    items.push_sc(sc!("\""));
  }
  // when the breakable starts with a comment (e.g. `RUN \` followed by a
  // comment line), emit the line continuation so the comment stays attached to
  // the instruction instead of being dropped or turning the rest into a comment
  if matches!(node.components.first(), Some(BreakableStringComponent::Comment(_))) {
    items.push_sc(continuation);
    items.push_signal(Signal::NewLine);
  }
  // a line continued within a quote is string content, so the printer must not
  // indent it: that would change the value and, because the added indentation
  // is content the next parse sees, grow it on every format
  let mut is_ignoring_indent = false;
  // lines holding only a line continuation at the end continue the instruction
  // to nothing, so they're dropped along with the continuation before them
  // (BuildKit trims the whitespace at the end of an instruction anyway)
  let len = node
    .components
    .iter()
    .rposition(|component| !is_blank_string(component))
    .map_or(0, |index| index + 1);
  let components = &node.components[..len];
  for (i, component) in components.iter().enumerate() {
    // comments lose their leading whitespace when parsed, so align them
    // with the surrounding arguments by reusing their indentation
    if matches!(component, BreakableStringComponent::Comment(_)) {
      let indentation = dedent(comment_indentation(components, i), context.dedent_width);
      if !indentation.is_empty() {
        // via gen_text so a tab indent becomes a Tab signal
        items.extend(gen_text(context.arena, indentation));
      }
    }
    items.extend(gen_node(component.into(), context));
    let ends_in_quote = use_quotes || context.collapse_shell_ws && context.shell_quote.is_some();
    if is_ignoring_indent && !ends_in_quote {
      items.push_signal(Signal::FinishIgnoringIndent);
      is_ignoring_indent = false;
    }
    if i < components.len() - 1 {
      if let BreakableStringComponent::String(text) = component {
        // When the component ends inside a quote, any trailing whitespace is
        // part of the (kept) string content, so don't add a separator space.
        // The instruction's own indentation at the start of a line isn't a
        // separator: a line holding only a line continuation is written at the
        // indentation of its stage, which would otherwise gain a space on the
        // next format. The first component starts after the keyword instead.
        let line_text = if i == 0 { text.content } else { dedent(text.content, context.dedent_width) };
        if !use_quotes && !ends_in_quote && line_text.ends_with(' ') {
          items.push_sc(space_continuation);
        } else {
          items.push_sc(continuation);
        }
      }
      if ends_in_quote && !is_ignoring_indent {
        items.push_signal(Signal::StartIgnoringIndent);
        is_ignoring_indent = true;
      }
      items.push_signal(Signal::NewLine);
    }
  }
  if is_ignoring_indent {
    items.push_signal(Signal::FinishIgnoringIndent);
  }
  if use_quotes {
    items.push_sc(sc!("\""));
  }

  context.gen_string_content = previous_gen_string_content;
  context.collapse_shell_ws = previous_collapse;
  context.shell_quote = previous_quote;
  items
}

/// Determines the indentation to use for a comment within a breakable string by
/// reusing the leading whitespace of the closest surrounding string component.
fn comment_indentation<'c>(components: &'c [BreakableStringComponent], index: usize) -> &'c str {
  let following = components[index + 1..].iter().find_map(string_leading_whitespace);
  if let Some(whitespace) = following {
    return whitespace;
  }
  components[..index].iter().rev().find_map(string_leading_whitespace).unwrap_or("")
}

fn string_leading_whitespace<'c>(component: &'c BreakableStringComponent) -> Option<&'c str> {
  match component {
    // a line holding only a line continuation is written without its
    // indentation, so it has none to reuse
    BreakableStringComponent::String(s) if !is_blank_string(component) => Some(&s.content[..s.content.len() - s.content.trim_start().len()]),
    _ => None,
  }
}

/// Whether the component is the text of a line holding only a line continuation.
fn is_blank_string(component: &BreakableStringComponent) -> bool {
  matches!(component, BreakableStringComponent::String(s) if s.content.trim_start_matches([' ', '\t']).is_empty())
}

/// Removes up to `width` leading spaces or tabs.
fn dedent(text: &str, width: usize) -> &str {
  let count = text.bytes().take(width).take_while(|b| matches!(b, b' ' | b'\t')).count();
  &text[count..]
}

fn gen_string<'a>(node: &'a SpannedString<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  if context.gen_string_content {
    // don't trim this because it's the content
    items.extend(gen_text(context.arena, node.content));
    return items;
  }

  // only the leading content string (right after the instruction prefix) has
  // its indentation trimmed; later lines keep their leading whitespace. when
  // the breakable starts with a comment there is no leading content string, so
  // every string preserves its indentation
  let should_trim = if let Some(Node::BreakableString(parent)) = context.parent() {
    matches!(parent.components.first(), Some(BreakableStringComponent::String(str)) if str.span == node.span)
  } else {
    true
  };
  let raw = context.span_text(&node.span);
  // strip the instruction's source indentation from a continued line so that
  // the printer re-indents it (whitespace within a quote is content, so keep it)
  let raw = if should_trim || context.shell_quote.is_some() {
    raw
  } else {
    dedent(raw, context.dedent_width)
  };

  if context.collapse_shell_ws {
    // run the quote-aware collapse on the raw text so significant whitespace
    // inside a quote is never stripped by a blind trim
    let collapsed = collapse_shell_whitespace(context.arena, raw, should_trim, &mut context.shell_quote);
    // trailing whitespace outside a quote is just a separator (represented by
    // the line-continuation marker), so drop it; inside a quote it is part of
    // the string and must be kept
    let text = if context.shell_quote.is_none() { collapsed.trim_end() } else { collapsed };
    items.extend(gen_text(context.arena, text));
  } else {
    let text = if should_trim { raw.trim() } else { raw.trim_end() };
    items.extend(gen_text(context.arena, text));
  }
  items
}

/// Collapses runs of two or more insignificant whitespace characters into a
/// single space within shell command text, leaving whitespace inside quotes and
/// after a backslash escape untouched. `quote` tracks the open quote across the
/// breakable string's components. Leading whitespace is kept as indentation
/// unless `drop_leading` is set (the leading content line, whose indentation is
/// trimmed away).
///
/// The text is borrowed when there's nothing to collapse, which is most of the
/// time, and otherwise built in the arena.
fn collapse_shell_whitespace<'a>(arena: &'a Arena, text: &'a str, drop_leading: bool, quote: &mut Option<char>) -> &'a str {
  // leading whitespace outside a quote is indentation: keep it, or drop it for
  // the leading content line
  let leading_end = if quote.is_none() {
    text.len() - text.trim_start_matches([' ', '\t']).len()
  } else {
    0
  };
  let start = if drop_leading { leading_end } else { 0 };

  // the characters that matter here are all ascii, so scanning the bytes is the
  // same as scanning the chars (the bytes of a multi-byte char never match one)
  let bytes = text.as_bytes();
  let mut collapsed: Option<bumpalo::collections::String<'a>> = None;
  let mut copied_end = start;
  let mut i = leading_end;
  while i < bytes.len() {
    match *quote {
      Some('\'') => {
        if bytes[i] == b'\'' {
          *quote = None;
        }
        i += 1;
      }
      Some(_) => match bytes[i] {
        // inside a double quote: a backslash escapes the next character
        b'\\' => i += 2,
        b'"' => {
          *quote = None;
          i += 1;
        }
        _ => i += 1,
      },
      None => match bytes[i] {
        b'\'' | b'"' => {
          *quote = Some(bytes[i] as char);
          i += 1;
        }
        // an escaped character (including `\ `) is kept verbatim
        b'\\' => i += 2,
        b' ' | b'\t' => {
          let run_end = i + bytes[i..].iter().take_while(|b| matches!(b, b' ' | b'\t')).count();
          if run_end - i > 1 {
            let collapsed = collapsed.get_or_insert_with(|| bumpalo::collections::String::with_capacity_in(text.len() - start, arena.bump()));
            collapsed.push_str(&text[copied_end..i]);
            collapsed.push(' ');
            copied_end = run_end;
          }
          i = run_end;
        }
        _ => i += 1,
      },
    }
  }

  match collapsed {
    Some(mut collapsed) => {
      collapsed.push_str(&text[copied_end..]);
      collapsed.into_bump_str()
    }
    None => &text[start..],
  }
}

/// A piece of an env value as BuildKit reads it.
#[derive(Clone, Copy)]
enum EnvValuePart<'a> {
  /// A character taken literally.
  Literal(char),
  /// A variable expansion (`$NAME` or `${...}`), kept as written.
  Expansion(&'a str),
}

/// Rewrites an env value as written in the Dockerfile as a single
/// double-quoted string with the same meaning. The value is read the way
/// BuildKit's shell lexer does: single quotes keep everything literally, double
/// quotes keep everything except `$` expansions and the escapes `\"`, `\$` and
/// `\\`, and outside quotes the escape character makes the next character
/// literal. Returns `None` for a value that can't be read that way, like one
/// with an unclosed quote, which is then kept as written.
fn double_quote_env_value<'a>(arena: &'a Arena, raw: &'a str, escape: char) -> Option<&'a str> {
  let is_escaped_in_double_quotes = |c: char| c == '"' || c == '$' || c == escape;
  let mut parts = EnvValueParts::new(raw, escape);
  let mut result = bumpalo::collections::String::with_capacity_in(raw.len() + 2, arena.bump());
  result.push('"');
  let mut next = parts.next();
  while let Some(part) = next {
    next = parts.next();
    match part {
      EnvValuePart::Literal(c) if c == escape => {
        // an escape character is only taken literally in double quotes when it
        // doesn't escape what follows it
        result.push(escape);
        let escapes_next = match next {
          Some(EnvValuePart::Literal(n)) => is_escaped_in_double_quotes(n),
          None | Some(EnvValuePart::Expansion(_)) => true,
        };
        if escapes_next {
          result.push(escape);
        }
      }
      EnvValuePart::Literal('$') => {
        // a dollar sign is only literal when it can't start an expansion
        let can_expand = match next {
          None => false,
          Some(EnvValuePart::Expansion(_)) => true,
          Some(EnvValuePart::Literal(n)) => n == '{' || is_env_name_char(n) || is_special_param(n),
        };
        if can_expand {
          result.push(escape);
        }
        result.push('$');
      }
      EnvValuePart::Literal(c) => {
        if is_escaped_in_double_quotes(c) {
          result.push(escape);
        }
        result.push(c);
      }
      EnvValuePart::Expansion(text) => {
        // `$NAME` followed by a literal name character would read as a longer
        // name once the quotes between them are gone
        let is_followed_by_name_char = matches!(next, Some(EnvValuePart::Literal(n)) if is_env_name_char(n));
        let is_name = text[1..].starts_with(|c: char| !is_special_param(c) || c == '0');
        if is_followed_by_name_char && is_name && !text.starts_with("${") {
          result.push_str("${");
          result.push_str(&text[1..]);
          result.push('}');
        } else {
          result.push_str(text);
        }
      }
    }
  }
  if parts.is_invalid {
    return None;
  }
  result.push('"');
  Some(result.into_bump_str())
}

/// Reads the parts of an env value as written. Stops early and sets
/// `is_invalid` for a value that can't be read, like one with an unclosed quote.
struct EnvValueParts<'a> {
  rest: &'a str,
  escape: char,
  quote: Option<char>,
  is_invalid: bool,
}

impl<'a> EnvValueParts<'a> {
  fn new(raw: &'a str, escape: char) -> Self {
    Self {
      rest: raw,
      escape,
      quote: None,
      is_invalid: false,
    }
  }

  /// Consumes `c`, the next character, as a literal.
  fn take_literal(&mut self, c: char) -> EnvValuePart<'a> {
    self.rest = &self.rest[c.len_utf8()..];
    EnvValuePart::Literal(c)
  }
}

impl<'a> Iterator for EnvValueParts<'a> {
  type Item = EnvValuePart<'a>;

  fn next(&mut self) -> Option<EnvValuePart<'a>> {
    loop {
      let text = self.rest;
      let Some(c) = text.chars().next() else {
        self.is_invalid |= self.quote.is_some();
        return None;
      };
      // the lines of a value continued within a quote are joined, without the
      // blank lines between them, which BuildKit drops
      if c == self.escape
        && let Some(after) = line_continuation_end(text, self.escape)
      {
        self.rest = skip_blank_lines(after);
        continue;
      }
      self.rest = &text[c.len_utf8()..];
      let part = match (self.quote, c) {
        (Some('\''), '\'') | (Some('"'), '"') => {
          self.quote = None;
          continue;
        }
        (Some('\''), c) => EnvValuePart::Literal(c),
        (_, '$') => {
          let Some((part, rest)) = read_dollar(text) else {
            self.is_invalid = true;
            return None;
          };
          // BuildKit joins the lines before reading a variable's name, so a name
          // right before a line continuation may run on into the next line, which
          // isn't read here (the value is kept as written)
          let is_braced = matches!(part, EnvValuePart::Expansion(expansion) if expansion.starts_with("${"));
          if !is_braced && line_continuation_end(rest, self.escape).is_some() {
            self.is_invalid = true;
            return None;
          }
          self.rest = rest;
          part
        }
        (Some(_), c) if c == self.escape => match self.rest.chars().next() {
          Some(n) if n == '"' || n == '$' || n == self.escape => self.take_literal(n),
          Some(_) => EnvValuePart::Literal(c),
          None => continue,
        },
        (None, '\'' | '"') => {
          self.quote = Some(c);
          continue;
        }
        (None, c) if c == self.escape => match self.rest.chars().next() {
          Some(n) => self.take_literal(n),
          None => continue,
        },
        (_, c) => EnvValuePart::Literal(c),
      };
      return Some(part);
    }
  }
}

/// Reads the `$` at the start of `text`, returning it with the text after it.
/// Returns `None` for a `${...}` with quotes or escapes in it, since those
/// aren't worth reading here.
fn read_dollar(text: &str) -> Option<(EnvValuePart<'_>, &str)> {
  let after = &text[1..];
  if after.starts_with('{') {
    let mut depth = 0;
    for (i, c) in after.char_indices() {
      match c {
        '{' => depth += 1,
        '}' => {
          depth -= 1;
          if depth == 0 {
            let (expansion, rest) = text.split_at(1 + i + 1);
            return Some((EnvValuePart::Expansion(expansion), rest));
          }
        }
        '\'' | '"' | '\\' | '`' | '\n' | '\r' => return None,
        _ => {}
      }
    }
    return None;
  }
  // like BuildKit: a run of digits, one special parameter, or a run of name
  // characters
  let name_len = match after.chars().next() {
    Some(c) if c.is_numeric() => after.len() - after.trim_start_matches(char::is_numeric).len(),
    Some(c) if is_special_param(c) => 1,
    _ => after.len() - after.trim_start_matches(is_env_name_char).len(),
  };
  if name_len == 0 {
    // a `$` that doesn't start a name is just a dollar sign
    return Some((EnvValuePart::Literal('$'), after));
  }
  let (expansion, rest) = text.split_at(1 + name_len);
  Some((EnvValuePart::Expansion(expansion), rest))
}

fn is_env_name_char(c: char) -> bool {
  c.is_alphanumeric() || c == '_'
}

fn is_special_param(c: char) -> bool {
  matches!(c, '@' | '*' | '#' | '?' | '-' | '$' | '!' | '0')
}

/// The input after a line continuation (the escape character, optional spaces
/// or tabs, and a newline) at the start of `text`.
fn line_continuation_end(text: &str, escape: char) -> Option<&str> {
  strip_line_end(text.strip_prefix(escape)?)
}

/// The text after the blank lines at its start, if any.
fn skip_blank_lines(mut text: &str) -> &str {
  while let Some(rest) = strip_line_end(text) {
    text = rest;
  }
  text
}

/// The text after optional spaces or tabs and a newline at its start.
fn strip_line_end(text: &str) -> Option<&str> {
  let rest = text.trim_start_matches([' ', '\t']);
  rest
    .strip_prefix("\r\n")
    .or_else(|| rest.strip_prefix('\n'))
    .or_else(|| rest.strip_prefix('\r'))
}

fn gen_copy_flag<'a>(node: &'a CopyFlag<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  // ex: --from=foo
  let mut items = PrintItems::new(context.arena);
  items.push_sc(sc!("--"));
  items.extend(gen_node((&node.name).into(), context));
  items.push_sc(sc!("="));
  items.extend(gen_node((&node.value).into(), context));
  items
}

fn gen_comment<'a>(comment: &SpannedComment<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  if !context.handled_comments.insert(comment.span.start) {
    return items;
  }

  items.extend(gen_comment_text(context.arena, comment.content));
  items.push_signal(Signal::ExpectNewLine);

  items
}

/// Recovers any comment inside an instruction's span that its generator didn't
/// already emit, so comments following a line continuation are never dropped.
/// Heredoc bodies are excluded — they are verbatim and may contain `#` lines —
/// and so are instructions that couldn't be parsed, which are written with
/// their comments as they were.
fn recover_dropped_comments<'a>(node: &Node<'a>, context: &mut Context<'a>) -> PrintItems<'a> {
  let mut items = PrintItems::new(context.arena);
  if node.is_comment() || matches!(node, Node::Unknown(_)) {
    return items;
  }
  let span = match node {
    Node::Heredoc(heredoc) => heredoc.instruction.span(),
    _ => node.span(),
  };
  let comments = {
    let interior = &context.text[span.start..span.end];
    parse_comments(context.arena.bump(), interior, span.start)
  };
  for comment in comments {
    if !context.handled_comments.contains(&comment.span.start) {
      items.extend(gen_comment(&comment, context));
    }
  }
  items
}

fn gen_comment_text<'a>(arena: &'a Arena, text: &'a str) -> PrintItems<'a> {
  // comments always retain their leading `#`(s); split them from the body text
  let text_start = text.find(|c| c != '#').unwrap_or(text.len());
  let comment_chars = &text[1..text_start];
  let body = &text[text_start..];
  let end_text = body.trim();
  // borrow the text when it's already formatted, which is most of the time
  let comment = if end_text.is_empty() {
    &text[..text_start]
  } else if body.strip_prefix(' ') == Some(end_text) {
    text
  } else {
    bumpalo::format!(in arena.bump(), "#{} {}", comment_chars, end_text).into_bump_str()
  };
  // via gen_text so an interior tab becomes a Tab signal rather than a raw tab
  // (which the printer rejects)
  gen_text(arena, comment)
}

/// Generates the text like `gen_from_raw_string`, but without splitting it into
/// lines and on tabs when it has neither, which is most of the time.
fn gen_text<'a>(arena: &'a Arena, text: &'a str) -> PrintItems<'a> {
  if memchr::memchr2(b'\n', b'\t', text.as_bytes()).is_some() {
    return gen_from_raw_string(arena, text);
  }
  let mut items = PrintItems::new(arena);
  if !text.is_empty() {
    items.push_str_runtime_width_computed(text);
  }
  items
}
