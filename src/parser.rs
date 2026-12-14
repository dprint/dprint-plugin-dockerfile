// A dockerfile parser built on the `monch` parser combinator library.
//
// The parser closely follows the grammar of the `dockerfile-parser` crate so
// that the formatter can rely on the same spans and structure. Byte spans are
// recovered from `&str` subslices via pointer arithmetic against the original
// input (see [`Parser::off`]). The tree is allocated in the provided arena.

use std::cell::Cell;

use dprint_core::formatting::bumpalo::Bump;
use dprint_core::formatting::bumpalo::collections::String as BumpString;
use dprint_core::formatting::bumpalo::collections::Vec as BumpVec;
use monch::*;

use crate::ast::*;

type PResult<'a, T> = Result<(&'a str, T), ParseErrorFailureError>;

/// Parses a Dockerfile from a string, allocating the tree in the arena.
pub fn parse<'a>(text: &'a str, bump: &'a Bump) -> Result<Dockerfile<'a>, ParseErrorFailureError> {
  let escape = detect_escape(text);
  let parser = Parser {
    base: text,
    escape,
    bump,
    has_comment_in_quote: Cell::new(false),
  };
  let instructions = parser.parse_dockerfile(text)?;
  Ok(Dockerfile::new(text, instructions, escape, bump))
}

/// Determines the escape character from a leading `# escape=` parser directive,
/// defaulting to `\`. Parser directives are `# name=value` comment lines at the
/// very top of the file; scanning stops at the first line that isn't one.
fn detect_escape(text: &str) -> char {
  for line in text.lines() {
    let trimmed = line.trim();
    let Some(directive) = trimmed.strip_prefix('#') else {
      break; // a blank line or instruction ends the directive section
    };
    let Some((name, value)) = directive.split_once('=') else {
      break; // a regular comment ends the directive section
    };
    let name = name.trim();
    if value.trim().is_empty() {
      break; // a directive needs a value, so this is a regular comment
    }
    if name.eq_ignore_ascii_case("escape") {
      return if value.trim() == "`" { '`' } else { '\\' };
    } else if !name.eq_ignore_ascii_case("syntax") && !name.eq_ignore_ascii_case("check") {
      break; // unknown directive is treated as a comment
    }
    // otherwise another directive (`syntax` or `check`) — keep looking
  }
  '\\'
}

/// The set of instruction keywords that have dedicated parsing. Everything else
/// is parsed as a [`MiscInstruction`].
const KEYWORDS: [&str; 11] = [
  "from",
  "run",
  "arg",
  "label",
  "copy",
  "entrypoint",
  "cmd",
  "env",
  "shell",
  "onbuild",
  "healthcheck",
];

struct Parser<'a> {
  base: &'a str,
  /// the line-continuation / escape character (`\` by default, `` ` `` under a
  /// `# escape=` directive)
  escape: char,
  /// the arena the tree is allocated in
  bump: &'a Bump,
  /// whether a quote in the instruction being parsed has a comment line in it,
  /// which BuildKit drops from the quote, so the instruction is kept as it was
  /// written whichever of its forms parses (ex. an exec form falling back to a
  /// shell form would reformat the quote)
  has_comment_in_quote: Cell<bool>,
}

impl<'a> Parser<'a> {
  fn parse_dockerfile(&self, mut input: &'a str) -> Result<&'a [Instruction<'a>], ParseErrorFailureError> {
    let mut instructions = BumpVec::new_in(self.bump);
    loop {
      // a meta step starts with optional insignificant whitespace
      let after_ws = skip_ws(input);
      if after_ws.is_empty() {
        break;
      }
      if let Some(rest) = strip_newline(after_ws) {
        // empty line
        input = rest;
        continue;
      }
      if after_ws.starts_with('#') {
        // a standalone comment line — the formatter re-discovers these by
        // scanning the gaps between instruction spans, so we just skip them
        input = skip_to_next_line(after_ws);
        continue;
      }

      // try to parse a structured instruction; if it can't be parsed (a bare
      // keyword, too few arguments, trailing junk, ...), keep it verbatim so
      // one malformed instruction doesn't fail the whole file
      self.has_comment_in_quote.set(false);
      let parsed = (|| {
        let (rest, instruction) = self.parse_instruction(after_ws)?;
        let (rest, instruction) = self.maybe_consume_heredocs(instruction, rest);
        let next = self.finish_line(rest)?;
        Ok::<_, ParseErrorFailureError>((next, instruction))
      })();
      match parsed {
        Ok((next, instruction)) if !self.has_comment_in_quote.get() => {
          instructions.push(instruction);
          input = next;
        }
        _ => {
          let (rest, instruction) = self.unknown_instruction(after_ws);
          instructions.push(Instruction::Unknown(instruction));
          input = rest;
        }
      }
    }
    Ok(instructions.into_bump_slice())
  }

  fn parse_instruction(&self, input: &'a str) -> PResult<'a, Instruction<'a>> {
    let (after_kw, keyword) = alpha0(input);
    if let Some(lower) = KEYWORDS.iter().find(|k| k.eq_ignore_ascii_case(keyword)) {
      // a known keyword is only honored if followed by argument whitespace,
      // otherwise it falls through to a misc instruction (matching the grammar)
      if let Some(after_arg_ws) = self.arg_ws(after_kw) {
        let start = self.off(input);
        // shell-form instructions keep a leading comment in their breakable
        // string rather than discarding it (see #12)
        let shell_start = self.arg_ws_keep_comments(after_kw).unwrap_or(after_arg_ws);
        return match *lower {
          "from" => self.parse_from(after_arg_ws, start),
          "run" => self.parse_shell_or_exec(shell_start, start, ExprKind::Run),
          "cmd" => self.parse_shell_or_exec(shell_start, start, ExprKind::Cmd),
          "entrypoint" => self.parse_shell_or_exec(shell_start, start, ExprKind::Entrypoint),
          "arg" => self.parse_arg(after_arg_ws, start),
          "label" => self.parse_label(after_kw, start),
          "copy" => self.parse_copy(after_kw, start),
          "env" => self.parse_env(after_kw, start),
          "shell" => self.parse_shell_or_exec(shell_start, start, ExprKind::Shell),
          // these wrap or normalize nested content; fall back to a misc
          // instruction if the structured form doesn't parse
          "onbuild" => self.parse_onbuild(after_arg_ws, start).or_else(|_| self.parse_misc(input)),
          "healthcheck" => self.parse_healthcheck(after_arg_ws, start).or_else(|_| self.parse_misc(input)),
          _ => unreachable!(),
        };
      }
    }
    self.parse_misc(input)
  }

  fn parse_from(&self, input: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let mut flags = BumpVec::new_in(self.bump);
    let mut input = input;

    // (arg_ws ~ from_flag)* — the first arg_ws was already consumed before the
    // first token, so peek a flag and only continue while flags are present
    while let Some((rest, name, value, span)) = self.parse_flag(input) {
      flags.push(FromFlag { span, name, value });
      match self.arg_ws(rest) {
        Some(next) => input = next,
        None => {
          input = rest;
          break;
        }
      }
    }

    let (after_image, image) = self.parse_image(input)?;
    let mut end = after_image;
    let mut alias = None;
    if let Some((rest, value)) = self.parse_alias(after_image) {
      alias = Some(value);
      end = rest;
    }

    let span = Span::new(start, self.off(end));
    let flags = flags.into_bump_slice();
    Ok((end, Instruction::From(FromInstruction { span, flags, image, alias })))
  }

  fn parse_image(&self, input: &'a str) -> PResult<'a, SpannedString<'a>> {
    let image = take_while(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '$' | '{' | '}' | '@'));
    match if_not_empty(image)(input) {
      Ok((rest, text)) => Ok((rest, self.spanned(input, rest, text))),
      Err(_) => Err(fail("missing from image")),
    }
  }

  fn parse_alias(&self, after_image: &'a str) -> Option<(&'a str, SpannedString<'a>)> {
    // from_alias_outer = arg_ws ~ ^"as" ~ arg_ws ~ from_alias
    let after_ws = self.arg_ws(after_image)?;
    let after_as = strip_prefix_ci(after_ws, "as")?;
    let alias_start = self.arg_ws(after_as)?;
    let alias = take_while(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'));
    let (rest, text) = if_not_empty(alias)(alias_start).ok()?;
    Some((rest, self.spanned(alias_start, rest, text)))
  }

  fn parse_shell_or_exec(&self, input: &'a str, start: usize, kind: ExprKind) -> PResult<'a, Instruction<'a>> {
    let (rest, span, expr) = if input.starts_with('[') {
      match self.string_array(input) {
        Ok((rest, array)) => {
          let span = Span::new(start, array.span.end);
          (rest, span, ShellOrExecExpr::Exec(array))
        }
        // not a valid exec form — fall back to shell form
        Err(_) => self.shell_expr(input, start)?,
      }
    } else {
      self.shell_expr(input, start)?
    };
    Ok((rest, kind.build(span, expr)))
  }

  fn shell_expr(&self, input: &'a str, start: usize) -> Result<(&'a str, Span, ShellOrExecExpr<'a>), ParseErrorFailureError> {
    let (rest, breakable) = self.any_breakable(input)?;
    let span = Span::new(start, breakable.span.end);
    Ok((rest, span, ShellOrExecExpr::Shell(breakable)))
  }

  fn parse_arg(&self, input: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let (after_name, name) = self.arg_name(input)?;
    let mut end = after_name;
    let mut value = None;
    if let Some(after_eq) = after_name.strip_prefix('=') {
      let (rest, v) = self.value_quoted_or(after_eq, |p, s| p.any_whitespace(s))?;
      value = Some(v);
      end = rest;
    }
    let span = Span::new(start, self.off(end));
    Ok((end, Instruction::Arg(ArgInstruction { span, name, value })))
  }

  fn arg_name(&self, input: &'a str) -> PResult<'a, SpannedString<'a>> {
    // ASCII_ALPHA ~ (ASCII_ALPHANUMERIC | "_")*
    let name = substring(pair(
      if_true(next_char, |c| c.is_ascii_alphabetic()),
      skip_while(|c| c.is_ascii_alphanumeric() || c == '_'),
    ));
    match name(input) {
      Ok((rest, text)) => Ok((rest, self.spanned(input, rest, text))),
      Err(_) => Err(fail("arg name is required")),
    }
  }

  fn parse_copy(&self, input: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let mut flags = BumpVec::new_in(self.bump);
    let mut paths: BumpVec<'a, SpannedString<'a>> = BumpVec::new_in(self.bump);
    let mut input = input;

    // (arg_ws ~ copy_flag)*
    while let Some(after_ws) = self.arg_ws(input) {
      match self.parse_flag(after_ws) {
        Some((rest, name, value, span)) => {
          flags.push(CopyFlag { span, name, value });
          input = rest;
        }
        // leave whitespace unconsumed for the pathspec/exec loop
        None => break,
      }
    }

    // the exec (JSON array) form: `COPY ["src", "dest"]`
    if let Some(after_ws) = self.arg_ws(input)
      && after_ws.starts_with('[')
      && let Ok((rest, array)) = self.string_array(after_ws)
    {
      let span = Span::new(start, array.span.end);
      return Ok((
        rest,
        Instruction::Copy(CopyInstruction {
          span,
          flags: flags.into_bump_slice(),
          args: CopyArgs::Exec(array),
        }),
      ));
    }

    // (arg_ws ~ copy_pathspec){2,}
    while let Some(after_ws) = self.arg_ws(input) {
      match self.any_whitespace(after_ws) {
        Ok((rest, text)) => {
          paths.push(self.spanned(after_ws, rest, text));
          input = rest;
        }
        Err(_) => break,
      }
    }

    if paths.len() < 2 {
      return Err(fail("copy requires at least one source and a destination"));
    }
    let destination = paths.pop().unwrap();
    let span = Span::new(start, destination.span.end);
    Ok((
      input,
      Instruction::Copy(CopyInstruction {
        span,
        flags: flags.into_bump_slice(),
        args: CopyArgs::Paths {
          sources: paths.into_bump_slice(),
          destination,
        },
      }),
    ))
  }

  fn parse_label(&self, after_kw: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let mut labels = BumpVec::new_in(self.bump);
    let input;

    if let Some((rest, label)) = self.label_single(after_kw) {
      labels.push(label);
      input = rest;
    } else {
      // (arg_ws ~ label_pair?)+
      let mut current = after_kw;
      while let Some(after_ws) = self.arg_ws(current) {
        match self.label_pair(after_ws) {
          Some((rest, label)) => {
            labels.push(label);
            current = rest;
          }
          None => {
            current = after_ws;
            break;
          }
        }
      }
      input = current;
      if labels.is_empty() {
        return Err(fail("label requires at least one key/value pair"));
      }
    }

    let end = labels.last().unwrap().span.end;
    let span = Span::new(start, end);
    let labels = labels.into_bump_slice();
    Ok((input, Instruction::Label(LabelInstruction { span, labels })))
  }

  /// Parses the undocumented but supported space-separated single label form
  /// (`LABEL name value`). The span includes the leading argument whitespace.
  fn label_single(&self, after_kw: &'a str) -> Option<(&'a str, Label<'a>)> {
    let input = self.arg_ws(after_kw)?;
    let (after_name, name) = self.label_name(input)?;
    // a single label is only valid when separated by whitespace (no `=`)
    let after_ws = self.arg_ws(after_name)?;
    let (rest, value) = self.label_value(after_ws)?;
    let span = Span::new(self.off(after_kw), value.span.end);
    Some((rest, Label { span, name, value }))
  }

  fn label_pair(&self, input: &'a str) -> Option<(&'a str, Label<'a>)> {
    let (after_name, name) = self.label_name(input)?;
    let after_eq = after_name.strip_prefix('=')?;
    let (rest, value) = self.label_value(after_eq)?;
    let span = Span::new(name.span.start, value.span.end);
    Some((rest, Label { span, name, value }))
  }

  /// A label name is either a quoted string or `any_equals` (text up to a
  /// space, newline or `=`).
  fn label_name(&self, input: &'a str) -> Option<(&'a str, SpannedString<'a>)> {
    if starts_with_quote(input) {
      return self.parse_quoted_string(input).ok();
    }
    let any_equals = take_while(|c: char| !is_ws(c) && !is_newline_char(c) && c != '=');
    let (rest, text) = if_not_empty(any_equals)(input).ok()?;
    Some((rest, self.spanned(input, rest, text)))
  }

  fn label_value(&self, input: &'a str) -> Option<(&'a str, SpannedString<'a>)> {
    if starts_with_quote(input) {
      return self.parse_quoted_string(input).ok();
    }
    let (rest, text) = self.any_whitespace(input).ok()?;
    Some((rest, self.spanned(input, rest, text)))
  }

  fn parse_env(&self, after_kw: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    if let Some((rest, var)) = self.env_single(after_kw) {
      let span = Span::new(start, var.span.end);
      let vars = std::slice::from_ref(self.bump.alloc(var));
      return Ok((rest, Instruction::Env(EnvInstruction { span, vars })));
    }

    // env_pairs = (arg_ws ~ env_pair?)+
    let mut vars = BumpVec::new_in(self.bump);
    let mut input = after_kw;
    while let Some(after_ws) = self.arg_ws(input) {
      match self.env_pair(after_ws) {
        Some((rest, var)) => {
          vars.push(var);
          input = rest;
        }
        None => {
          input = after_ws;
          break;
        }
      }
    }
    if vars.is_empty() {
      return Err(fail("env requires a key/value pair"));
    }
    let span = Span::new(start, vars.last().unwrap().span.end);
    let vars = vars.into_bump_slice();
    Ok((input, Instruction::Env(EnvInstruction { span, vars })))
  }

  /// The space-separated single env form (`ENV name value`), where the value
  /// may be a breakable multi-line string.
  fn env_single(&self, after_kw: &'a str) -> Option<(&'a str, EnvVar<'a>)> {
    let input = self.arg_ws(after_kw)?;
    let (after_name, key) = self.env_name(input)?;
    // a single env is only valid when separated by whitespace (no `=`)
    let after_ws = self.arg_ws(after_name)?;
    let (rest, value) = if starts_with_quote(after_ws) {
      let (rest, s) = self.parse_quoted_string(after_ws).ok()?;
      (rest, self.breakable_from_string(s))
    } else {
      let (rest, value) = self.any_breakable(after_ws).ok()?;
      (rest, self.trim_value_end(value))
    };
    let span = Span::new(key.span.start, value.span.end);
    Some((rest, EnvVar { span, key, value }))
  }

  /// Removes the whitespace after the text of a value written in the
  /// space-separated form, which BuildKit trims from the end of the instruction
  /// rather than keeping in the value (ex. `ENV PATH /bin `).
  fn trim_value_end(&self, value: BreakableString<'a>) -> BreakableString<'a> {
    // the lines after the last one with text hold only line continuations or
    // comments, which add nothing to the value
    let Some((index, text)) = value.components.iter().enumerate().rev().find_map(|(index, component)| match component {
      BreakableStringComponent::String(s) if !s.content.trim_start_matches([' ', '\t']).is_empty() => Some((index, s)),
      _ => None,
    }) else {
      return value;
    };
    // BuildKit trims with Go's `strings.TrimSpace`, which trims any unicode
    // whitespace
    let len = text.content.trim_end_matches(char::is_whitespace).len();
    if len == text.content.len() {
      return value;
    }
    let text = SpannedString {
      span: Span::new(text.span.start, text.span.start + len),
      content: &text.content[..len],
    };
    let end = if index + 1 == value.components.len() { text.span.end } else { value.span.end };
    let mut components = BumpVec::from_iter_in(value.components.iter().cloned(), self.bump);
    components[index] = BreakableStringComponent::String(text);
    BreakableString {
      span: Span::new(value.span.start, end),
      components: components.into_bump_slice(),
    }
  }

  fn env_pair(&self, input: &'a str) -> Option<(&'a str, EnvVar<'a>)> {
    let (after_name, key) = self.env_name(input)?;
    let after_eq = after_name.strip_prefix('=')?;
    let (rest, value) = if starts_with_quote(after_eq) {
      let (rest, s) = self.parse_quoted_string(after_eq).ok()?;
      (rest, self.breakable_from_string(s))
    } else {
      let (rest, value) = self.env_value(after_eq)?;
      (rest, self.breakable_from_string(value))
    };
    let span = Span::new(key.span.start, value.span.end);
    Some((rest, EnvVar { span, key, value }))
  }

  /// An unquoted env value. Like `any_whitespace` but a backslash escapes the
  /// following character (e.g. `\ ` keeps a space in the value), per Docker's
  /// rules. The span covers the raw text; the content has escapes resolved so
  /// the formatter can re-quote values that contain spaces.
  fn env_value(&self, input: &'a str) -> Option<(&'a str, SpannedString<'a>)> {
    let mut end = input.len();
    let mut chars = input.char_indices();
    while let Some((i, c)) = chars.next() {
      if c == self.escape {
        if line_continuation(&input[i..], self.escape).is_some() {
          end = i;
          break;
        }
        chars.next(); // the escaped character is part of the value
        continue;
      }
      if is_ws(c) || is_newline_char(c) {
        end = i;
        break;
      }
    }
    if end == 0 {
      return None;
    }
    let rest = &input[end..];
    let raw = &input[..end];
    Some((
      rest,
      SpannedString {
        span: self.span(input, rest),
        content: unescape(self.bump, raw, self.escape),
      },
    ))
  }

  fn env_name(&self, input: &'a str) -> Option<(&'a str, SpannedString<'a>)> {
    let name = take_while(|c: char| c.is_ascii_alphanumeric() || c == '_');
    let (rest, text) = if_not_empty(name)(input).ok()?;
    Some((rest, self.spanned(input, rest, text)))
  }

  fn parse_onbuild(&self, input: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let (rest, inner) = self.parse_instruction(input)?;
    let span = Span::new(start, inner.span().end);
    Ok((
      rest,
      Instruction::Onbuild(OnbuildInstruction {
        span,
        instruction: self.bump.alloc(inner),
      }),
    ))
  }

  fn parse_healthcheck(&self, input: &'a str, start: usize) -> PResult<'a, Instruction<'a>> {
    let mut flags = BumpVec::new_in(self.bump);
    let mut input = input;
    // [OPTIONS] — the first arg_ws was consumed before the first token
    while let Some((rest, name, value, span)) = self.parse_flag_with(input, |c| c.is_ascii_alphanumeric() || c == '-') {
      flags.push(HealthcheckFlag { span, name, value });
      match self.arg_ws(rest) {
        Some(next) => input = next,
        None => {
          input = rest;
          break;
        }
      }
    }

    let flags = flags.into_bump_slice();

    // the `NONE` form has no nested instruction
    if let Some(after) = strip_prefix_ci(input, "none")
      && (after.is_empty() || after.starts_with(is_ws) || starts_with_newline(after))
    {
      let span = Span::new(start, self.off(after));
      return Ok((after, Instruction::Healthcheck(HealthcheckInstruction { span, flags, cmd: None })));
    }

    // otherwise a nested instruction follows (normally `CMD ...`)
    let (rest, inner) = self.parse_instruction(input)?;
    let span = Span::new(start, inner.span().end);
    Ok((
      rest,
      Instruction::Healthcheck(HealthcheckInstruction {
        span,
        flags,
        cmd: Some(self.bump.alloc(inner)),
      }),
    ))
  }

  fn parse_misc(&self, input: &'a str) -> PResult<'a, Instruction<'a>> {
    let start = self.off(input);
    let (after_kw, keyword) = alpha0(input);
    if keyword.is_empty() {
      return Err(fail("unexpected character"));
    }
    let instruction = self.spanned(input, after_kw, keyword);
    let (rest, arguments) = self.any_breakable(after_kw)?;
    let span = Span::new(start, arguments.span.end);
    Ok((rest, Instruction::Misc(MiscInstruction { span, instruction, arguments })))
  }

  // -- shared token parsers --

  /// Parses a `--name=value` flag whose name is ASCII-alphabetic (as in `FROM`
  /// and `COPY`). Returns `None` (a recoverable backtrace) if the input doesn't
  /// form a flag, so callers can treat it as another token.
  fn parse_flag(&self, input: &'a str) -> Option<(&'a str, SpannedString<'a>, SpannedString<'a>, Span)> {
    self.parse_flag_with(input, |c| c.is_ascii_alphabetic())
  }

  /// Like [`Parser::parse_flag`] but with a caller-supplied name character set
  /// (e.g. `HEALTHCHECK` flags such as `--start-period` allow dashes).
  fn parse_flag_with(&self, input: &'a str, name_char: impl Fn(char) -> bool) -> Option<(&'a str, SpannedString<'a>, SpannedString<'a>, Span)> {
    let after_dashes = input.strip_prefix("--")?;
    let (after_name, name_text) = if_not_empty(take_while(name_char))(after_dashes).ok()?;
    let after_eq = after_name.strip_prefix('=')?;
    let (rest, value_text) = self.any_whitespace(after_eq).ok()?;
    let name = self.spanned(after_dashes, after_name, name_text);
    let value = self.spanned(after_eq, rest, value_text);
    let span = Span::new(self.off(input), self.off(rest));
    Some((rest, name, value, span))
  }

  /// Parses a quoted string, returning a span that includes the surrounding
  /// quotes and content with the quotes removed and escapes resolved.
  fn parse_quoted_string(&self, input: &'a str) -> PResult<'a, SpannedString<'a>> {
    let quote = match input.chars().next() {
      Some(c @ ('"' | '\'' | '`')) => c,
      _ => return Err(fail("expected quoted string")),
    };
    let mut chars = input.char_indices();
    chars.next(); // opening quote
    let mut end = None;
    while let Some((i, c)) = chars.next() {
      if c == '\\' {
        chars.next(); // skip the escaped character
        continue;
      }
      if c == quote {
        end = Some(i + c.len_utf8());
        break;
      }
    }
    let Some(end) = end else {
      return Err(fail("unterminated quoted string"));
    };
    // BuildKit drops the comment lines of a continued instruction even within a
    // quote, while the content here would keep them, so an instruction with such
    // a quote is kept as it was written
    if has_dropped_comment_line(&input[..end], self.escape) {
      self.has_comment_in_quote.set(true);
      return Err(fail("quoted string with a comment line"));
    }
    let rest = &input[end..];
    let content = unquote(self.bump, &input[..end]);
    Ok((rest, self.spanned(input, rest, content)))
  }

  /// Parses a string array (`[ "a", "b" ]`) with the relaxed whitespace and
  /// optional trailing comma the grammar allows.
  fn string_array(&self, input: &'a str) -> PResult<'a, StringArray<'a>> {
    let start = input.strip_prefix('[').ok_or_else(|| fail("expected ["))?;
    let mut s = self.arg_ws_maybe(start);
    let mut elements = BumpVec::new_in(self.bump);

    if let Some(rest) = s.strip_prefix(']') {
      return Ok((
        rest,
        StringArray {
          span: Span::new(self.off(input), self.off(rest)),
          elements: &[],
        },
      ));
    }

    let (rest, first) = self.parse_quoted_string(s)?;
    elements.push(first);
    s = rest;
    loop {
      let after_ws = self.arg_ws_maybe(s);
      let Some(after_comma) = after_ws.strip_prefix(',') else {
        s = after_ws;
        break;
      };
      let after_comma = self.arg_ws_maybe(after_comma);
      if after_comma.starts_with(']') {
        s = after_comma;
        break;
      }
      let (rest, element) = self.parse_quoted_string(after_comma)?;
      elements.push(element);
      s = rest;
    }

    let s = self.arg_ws_maybe(s);
    let rest = s.strip_prefix(']').ok_or_else(|| fail("expected ]"))?;
    Ok((
      rest,
      StringArray {
        span: Span::new(self.off(input), self.off(rest)),
        elements: elements.into_bump_slice(),
      },
    ))
  }

  /// Parses a breakable string: content split across lines by `\` line
  /// continuations and interspersed with comment lines.
  fn any_breakable(&self, input: &'a str) -> PResult<'a, BreakableString<'a>> {
    let mut components: BumpVec<'a, BreakableStringComponent<'a>> = BumpVec::new_in(self.bump);
    let mut s = input;
    loop {
      let after_ws = skip_ws(s);
      // a `#` only starts a comment at the start of a line, and anywhere else
      // it's part of the instruction (ex. `ENV COLOR #fff`)
      if after_ws.starts_with('#') && self.is_line_start(after_ws) {
        // comment_line — leading whitespace is stripped (matching the grammar),
        // the formatter realigns the comment later
        let line_end = match after_ws.find(['\n', '\r']) {
          Some(i) => &after_ws[i..],
          None => "",
        };
        let content = &after_ws[..after_ws.len() - line_end.len()];
        let span = self.span(after_ws, line_end);
        components.push(BreakableStringComponent::Comment(SpannedComment { span, content }));
        // comment_line ~ NEWLINE? — and a comment always continues the string
        s = skip_empty_lines(strip_newline(line_end).unwrap_or(line_end));
        if s.is_empty() {
          break;
        }
        continue;
      }

      let (after_content, content) = take_any_content(s, self.escape);
      // a line holding only a line continuation (ex. a `\` spacing out the
      // commands of a `RUN`) continues the instruction for BuildKit, so it's an
      // empty part of the string rather than its end
      if content.is_empty() && (components.is_empty() || line_continuation(s, self.escape).is_none()) {
        break;
      }
      let span = self.span(s, after_content);
      components.push(BreakableStringComponent::String(SpannedString { span, content }));
      s = after_content;
      match line_continuation(s, self.escape) {
        Some(rest) => {
          // like BuildKit, empty lines in a continued instruction are skipped
          // rather than ending it
          s = skip_empty_lines(rest);
          if s.is_empty() {
            break;
          }
        }
        None => break,
      }
    }

    if components.is_empty() {
      return Err(fail("expected content"));
    }
    let end = component_end(components.last().unwrap());
    let span = Span::new(self.off(input), end);
    let components = components.into_bump_slice();
    Ok((s, BreakableString { span, components }))
  }

  /// Whether only spaces and tabs come before `s` on its line, which is where a
  /// `#` starts a comment for BuildKit.
  fn is_line_start(&self, s: &'a str) -> bool {
    let before = self.base[..self.off(s)].trim_end_matches([' ', '\t']);
    before.is_empty() || before.ends_with(['\n', '\r'])
  }

  /// Consumes one or more units of argument whitespace: insignificant spaces or
  /// line continuations followed by any number of comment or empty lines.
  /// Returns `None` if nothing was consumed.
  fn arg_ws(&self, input: &'a str) -> Option<&'a str> {
    self.arg_ws_inner(input, true)
  }

  /// Like [`Parser::arg_ws`] but stops at a comment line rather than consuming
  /// it. Used before breakable shell content so a comment that follows the
  /// keyword's continuation (e.g. `RUN \` then `# note`) is preserved in the
  /// breakable string instead of being discarded.
  fn arg_ws_keep_comments(&self, input: &'a str) -> Option<&'a str> {
    self.arg_ws_inner(input, false)
  }

  fn arg_ws_inner(&self, input: &'a str, consume_comments: bool) -> Option<&'a str> {
    let mut s = input;
    loop {
      let after_ws = skip_ws(s);
      if after_ws.len() != s.len() {
        s = after_ws;
        continue;
      }
      let Some(after_cont) = line_continuation(s, self.escape) else { break };
      s = after_cont;
      loop {
        if consume_comments && let Some(rest) = comment_line(s) {
          s = rest;
          continue;
        }
        if let Some(rest) = empty_line(s) {
          s = rest;
        } else {
          break;
        }
      }
    }
    if s.len() == input.len() { None } else { Some(s) }
  }

  fn arg_ws_maybe(&self, input: &'a str) -> &'a str {
    self.arg_ws(input).unwrap_or(input)
  }

  /// `any_whitespace`: consumes characters until insignificant whitespace, a
  /// newline, or a line continuation. Requires at least one character.
  fn any_whitespace(&self, input: &'a str) -> PResult<'a, &'a str> {
    let mut end = input.len();
    for (i, c) in input.char_indices() {
      if is_ws(c) || is_newline_char(c) || (c == self.escape && is_line_continuation_at(input, i, self.escape)) {
        end = i;
        break;
      }
    }
    if end == 0 {
      return Err(fail("expected argument"));
    }
    Ok((&input[end..], &input[..end]))
  }

  fn value_quoted_or(&self, input: &'a str, fallback: impl Fn(&Self, &'a str) -> PResult<'a, &'a str>) -> PResult<'a, SpannedString<'a>> {
    if starts_with_quote(input) {
      return self.parse_quoted_string(input);
    }
    let (rest, text) = fallback(self, input)?;
    Ok((rest, self.spanned(input, rest, text)))
  }

  /// After an instruction, consumes trailing whitespace and a single line
  /// separator. Tolerates a trailing comment on the same line.
  fn finish_line(&self, input: &'a str) -> Result<&'a str, ParseErrorFailureError> {
    let rest = skip_ws(input);
    if rest.is_empty() {
      return Ok(rest);
    }
    if let Some(rest) = strip_newline(rest) {
      return Ok(rest);
    }
    if rest.starts_with('#') {
      // a trailing comment line — already consumed by some breakable forms, but
      // tolerate it here too so the formatter can re-discover it in the gap
      return Ok(skip_to_next_line(rest));
    }
    if let Some(after) = line_continuation(rest, self.escape) {
      // a line with content after it, past any comment lines, continues the
      // instruction onto a line that wasn't parsed as part of it (ex. `ARG A=1 \`
      // above `B=2`)
      let next = skip_comment_lines(after);
      if skip_ws(next).is_empty() || empty_line(next).is_some() {
        // a dangling line continuation (e.g. a trailing `\`) — Docker treats it as
        // a continuation to nothing, so just drop it
        return Ok(after);
      }
    }
    Err(ParseErrorFailureError::new(format!("unexpected character at: {}", snippet(rest))))
  }

  /// Takes an instruction that couldn't be parsed as it was written (trailing
  /// whitespace trimmed), along with the lines that continue it, since parsing
  /// those as instructions of their own would change what BuildKit reads. Like
  /// BuildKit, comment and blank lines don't end a continued instruction.
  /// Returns the input positioned after the newline of the last line it takes.
  fn unknown_instruction(&self, input: &'a str) -> (&'a str, SpannedString<'a>) {
    let start = self.off(input);
    let mut end = start;
    let mut s = input;
    let mut is_first_line = true;
    let mut is_continued = true;
    while is_continued && !s.is_empty() {
      let line_end = s.find(['\n', '\r']).unwrap_or(s.len());
      let line = &s[..line_end];
      s = strip_newline(&s[line_end..]).unwrap_or(&s[line_end..]);
      let text = line.trim_start_matches([' ', '\t']);
      if is_first_line || !(text.is_empty() || text.starts_with('#')) {
        end = self.off(line) + line.trim_end_matches([' ', '\t']).len();
        is_continued = ends_with_line_continuation(line, self.escape);
      }
      is_first_line = false;
    }
    let span = Span::new(start, end);
    (
      s,
      SpannedString {
        span,
        content: &self.base[start..end],
      },
    )
  }

  /// If the just-parsed instruction's first line declares heredocs, consume
  /// their bodies (verbatim) and wrap the instruction in a [`HeredocInstruction`].
  /// `rest` is positioned at the newline ending the instruction's first line.
  fn maybe_consume_heredocs(&self, instruction: Instruction<'a>, rest: &'a str) -> (&'a str, Instruction<'a>) {
    let first_line = &self.base[instruction.span().start..self.off(rest)];
    // most instructions have no heredoc, so skip splitting them into tokens when
    // there's no `<<` in them
    if memchr::memmem::find(first_line.as_bytes(), b"<<").is_none() {
      return (rest, instruction);
    }
    let delimiters = find_heredoc_delimiters(self.bump, first_line);
    if delimiters.is_empty() {
      return (rest, instruction);
    }
    // a body can only follow if there's a newline after the first line
    let Some(body_start) = strip_newline(rest) else {
      return (rest, instruction);
    };
    // bail (leaving the instruction unwrapped) if a heredoc is unterminated, so
    // a false-positive `<<` never swallows the rest of the file
    let Some((after, body_end)) = self.consume_heredoc_bodies(body_start, &delimiters) else {
      return (rest, instruction);
    };
    let body = &self.base[self.off(body_start)..body_end];
    let span = Span::new(instruction.span().start, body_end);
    let instruction = Instruction::Heredoc(HeredocInstruction {
      span,
      instruction: self.bump.alloc(instruction),
      body,
    });
    (after, instruction)
  }

  /// Consumes heredoc bodies for `delimiters` in order, returning the input
  /// positioned at the newline after the final closing delimiter together with
  /// the byte offset where the body ends. Returns `None` if any heredoc reaches
  /// end-of-input without its closing delimiter.
  fn consume_heredoc_bodies(&self, body_start: &'a str, delimiters: &[Heredoc<'_>]) -> Option<(&'a str, usize)> {
    let mut cur = body_start;
    let mut final_rest = body_start;
    let mut end_off = self.off(body_start);
    for delim in delimiters {
      loop {
        if cur.is_empty() {
          return None;
        }
        let (line, after) = match cur.find(['\n', '\r']) {
          Some(i) => (&cur[..i], &cur[i..]),
          None => (cur, &cur[cur.len()..]),
        };
        let closed = delim.matches(line);
        end_off = self.off(after);
        final_rest = after;
        cur = strip_newline(after).unwrap_or(after);
        if closed {
          break;
        }
        if after.is_empty() {
          return None;
        }
      }
    }
    Some((final_rest, end_off))
  }

  // -- span helpers --

  /// The byte offset of `s` within the original input. `s` is normally a
  /// subslice of `base`, but combinators (including monch's) return a bare `""`
  /// literal when they consume to the end of input; that literal's pointer is
  /// not within `base`, so treat any out-of-range slice as end-of-input.
  fn off(&self, s: &'a str) -> usize {
    let base_start = self.base.as_ptr() as usize;
    let s_start = s.as_ptr() as usize;
    if s_start < base_start || s_start > base_start + self.base.len() {
      self.base.len()
    } else {
      s_start - base_start
    }
  }

  fn span(&self, from: &'a str, to: &'a str) -> Span {
    Span::new(self.off(from), self.off(to))
  }

  fn spanned(&self, from: &'a str, to: &'a str, content: &'a str) -> SpannedString<'a> {
    SpannedString {
      span: self.span(from, to),
      content,
    }
  }

  fn breakable_from_string(&self, s: SpannedString<'a>) -> BreakableString<'a> {
    BreakableString {
      span: s.span,
      components: std::slice::from_ref(self.bump.alloc(BreakableStringComponent::String(s))),
    }
  }
}

/// Which `ShellOrExecExpr`-carrying instruction is being parsed.
#[derive(Clone, Copy)]
enum ExprKind {
  Run,
  Cmd,
  Entrypoint,
  Shell,
}

impl ExprKind {
  fn build<'a>(self, span: Span, expr: ShellOrExecExpr<'a>) -> Instruction<'a> {
    match self {
      ExprKind::Run => Instruction::Run(RunInstruction { span, expr }),
      ExprKind::Cmd => Instruction::Cmd(CmdInstruction { span, expr }),
      ExprKind::Entrypoint => Instruction::Entrypoint(EntrypointInstruction { span, expr }),
      ExprKind::Shell => Instruction::Shell(ShellInstruction { span, expr }),
    }
  }
}

/// A heredoc declaration found on an instruction's first line.
struct Heredoc<'a> {
  /// The delimiter word, with its shell quoting removed.
  word: &'a str,
  /// `true` for the `<<-` form, where the closing delimiter may be tab-indented.
  strip_tabs: bool,
}

impl Heredoc<'_> {
  /// Whether `line` (already stripped of its line ending) closes this heredoc.
  fn matches(&self, line: &str) -> bool {
    if self.strip_tabs {
      line.trim_start_matches('\t') == self.word
    } else {
      line == self.word
    }
  }
}

/// Finds the heredoc declarations on an instruction's first line, mirroring
/// BuildKit: the line is split into shell words (respecting quotes and
/// escapes), and a word declares a heredoc when it's an optional file
/// descriptor, `<<` (or `<<-`) and a delimiter containing no `<`. The
/// delimiter has its quotes removed, so `<<"EOF"` and `<<'EOF'` close on `EOF`.
fn find_heredoc_delimiters<'a>(bump: &'a Bump, first_line: &'a str) -> BumpVec<'a, Heredoc<'a>> {
  BumpVec::from_iter_in(ShellWords { rest: first_line }.filter_map(|word| parse_heredoc_word(bump, word)), bump)
}

/// Parses one shell word as a heredoc declaration, matching BuildKit's
/// `^(\d*)<<(-?)([^<]*)$` followed by quote removal on the delimiter.
fn parse_heredoc_word<'a>(bump: &'a Bump, word: &'a str) -> Option<Heredoc<'a>> {
  let rest = word.trim_start_matches(|c: char| c.is_ascii_digit());
  let rest = rest.strip_prefix("<<")?;
  let (strip_tabs, rest) = match rest.strip_prefix('-') {
    Some(rest) => (true, rest),
    None => (false, rest),
  };
  if rest.is_empty() || rest.contains('<') {
    return None;
  }
  let word = remove_shell_quotes(bump, rest)?;
  if word.is_empty() {
    return None;
  }
  Some(Heredoc { word, strip_tabs })
}

/// Splits a line into shell words on unquoted whitespace, keeping each word's
/// quotes and escapes as written.
struct ShellWords<'a> {
  rest: &'a str,
}

impl<'a> Iterator for ShellWords<'a> {
  type Item = &'a str;

  fn next(&mut self) -> Option<&'a str> {
    let s = self.rest.trim_start();
    if s.is_empty() {
      self.rest = s;
      return None;
    }
    let mut quote = None;
    let mut escaped = false;
    let mut end = s.len();
    for (i, c) in s.char_indices() {
      if escaped {
        escaped = false;
        continue;
      }
      match (quote, c) {
        (Some('\''), '\'') => quote = None,
        (Some('\''), _) => {}
        (_, '\\') => escaped = true,
        (Some('"'), '"') => quote = None,
        (Some(_), _) => {}
        (None, '\'' | '"') => quote = Some(c),
        (None, c) if c.is_whitespace() => {
          end = i;
          break;
        }
        (None, _) => {}
      }
    }
    self.rest = &s[end..];
    Some(&s[..end])
  }
}

/// Removes shell quoting from a word: quotes drop out, and a backslash escapes
/// the next character outside single quotes (inside double quotes, only `"`,
/// `\`, `$` and `` ` ``). Returns `None` if a quote is left unclosed. A word
/// with nothing to remove borrows from the input.
fn remove_shell_quotes<'a>(bump: &'a Bump, s: &'a str) -> Option<&'a str> {
  if !s.contains(['\'', '"', '\\']) {
    return Some(s);
  }

  let mut result = BumpString::with_capacity_in(s.len(), bump);
  let mut quote = None;
  let mut chars = s.chars().peekable();
  while let Some(c) = chars.next() {
    match (quote, c) {
      (Some('\''), '\'') | (Some('"'), '"') => quote = None,
      (Some('\''), c) => result.push(c),
      (Some(_), '\\') => match chars.peek() {
        Some(&next @ ('"' | '\\' | '$' | '`')) => {
          result.push(next);
          chars.next();
        }
        _ => result.push('\\'),
      },
      (None, '\\') => match chars.next() {
        Some(next) => result.push(next),
        None => result.push('\\'),
      },
      (None, '\'' | '"') => quote = Some(c),
      (_, c) => result.push(c),
    }
  }
  if quote.is_some() {
    return None;
  }
  Some(result.into_bump_str())
}

fn component_end(component: &BreakableStringComponent) -> usize {
  match component {
    BreakableStringComponent::String(s) => s.span.end,
    BreakableStringComponent::Comment(c) => c.span.end,
  }
}

// -- free-function string scanners --

fn is_ws(c: char) -> bool {
  c == ' ' || c == '\t'
}

fn is_newline_char(c: char) -> bool {
  c == '\n' || c == '\r'
}

fn starts_with_newline(s: &str) -> bool {
  matches!(s.as_bytes().first(), Some(b'\n' | b'\r'))
}

fn starts_with_quote(s: &str) -> bool {
  matches!(s.chars().next(), Some('"' | '\'' | '`'))
}

fn skip_ws(s: &str) -> &str {
  skip_while(is_ws)(s).map(|(rest, _)| rest).unwrap_or(s)
}

/// Consumes a run of ASCII alphabetic characters (possibly empty).
fn alpha0(input: &str) -> (&str, &str) {
  take_while(|c: char| c.is_ascii_alphabetic())(input).unwrap_or((input, ""))
}

fn strip_newline(s: &str) -> Option<&str> {
  s.strip_prefix("\r\n").or_else(|| s.strip_prefix('\n')).or_else(|| s.strip_prefix('\r'))
}

fn skip_to_next_line(s: &str) -> &str {
  match s.find(['\n', '\r']) {
    Some(i) => strip_newline(&s[i..]).unwrap_or(&s[i..]),
    None => "",
  }
}

/// Strips a case-insensitive keyword prefix, returning the remaining input.
/// `keyword` is ASCII, so `s.get` keeps this panic-free even when `s` begins
/// with a multibyte character that straddles `keyword.len()`.
fn strip_prefix_ci<'a>(s: &'a str, keyword: &str) -> Option<&'a str> {
  let prefix = s.get(..keyword.len())?;
  if prefix.eq_ignore_ascii_case(keyword) {
    Some(&s[keyword.len()..])
  } else {
    None
  }
}

/// A line continuation: the escape character followed by insignificant
/// whitespace and a newline (or end of input — a dangling continuation). The
/// escape character is `\` by default, or `` ` `` under a `# escape=` directive.
fn line_continuation(s: &str, escape: char) -> Option<&str> {
  let rest = s.strip_prefix(escape)?;
  let rest = skip_ws(rest);
  match strip_newline(rest) {
    Some(rest) => Some(rest),
    // a continuation at end of input dangles; treat it as one so the trailing
    // escape character isn't kept (which would not round-trip)
    None if rest.is_empty() => Some(rest),
    None => None,
  }
}

/// Whether the escape character at `index` of the text starts a line
/// continuation. Like BuildKit, one right after another escape character
/// doesn't, so a line ending in an escaped one (ex. `COPY a C:\\dir\\`) ends
/// the instruction.
fn is_line_continuation_at(text: &str, index: usize, escape: char) -> bool {
  // the escape character is ascii, which no byte of a multi-byte char is
  (index == 0 || text.as_bytes()[index - 1] != escape as u8) && line_continuation(&text[index..], escape).is_some()
}

/// Whether a line (without its line break) continues onto the next one for
/// BuildKit: it ends in the escape character, optionally followed by spaces or
/// tabs, which isn't itself escaped by another one before it.
fn ends_with_line_continuation(line: &str, escape: char) -> bool {
  match line.trim_end_matches([' ', '\t']).strip_suffix(escape) {
    Some(before) => !before.ends_with(escape),
    None => false,
  }
}

/// Whether a line of the text is a comment line that BuildKit drops from a
/// continued instruction: one after a line ending in a line continuation, past
/// any blank lines, which it drops too.
fn has_dropped_comment_line(text: &str, escape: char) -> bool {
  // most quotes are on a single line
  if memchr::memchr(b'\n', text.as_bytes()).is_none() {
    return false;
  }
  let mut is_continued = false;
  for line in text.split('\n') {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let line_text = line.trim_start_matches([' ', '\t']);
    if is_continued && line_text.starts_with('#') {
      return true;
    }
    if !(is_continued && line_text.is_empty()) {
      is_continued = ends_with_line_continuation(line, escape);
    }
  }
  false
}

/// `comment_line` = `ws* ~ comment ~ NEWLINE?`. Returns the remaining input.
fn comment_line(s: &str) -> Option<&str> {
  let rest = skip_ws(s);
  if !rest.starts_with('#') {
    return None;
  }
  Some(skip_to_next_line(rest))
}

/// `empty_line` = `ws* ~ NEWLINE`.
fn empty_line(s: &str) -> Option<&str> {
  strip_newline(skip_ws(s))
}

/// Skips any number of empty or whitespace-only lines.
fn skip_empty_lines(mut s: &str) -> &str {
  while let Some(rest) = empty_line(s) {
    s = rest;
  }
  s
}

/// Skips any number of comment lines.
fn skip_comment_lines(mut s: &str) -> &str {
  while let Some(rest) = comment_line(s) {
    s = rest;
  }
  s
}

/// `any_content`: consumes characters until a newline or line continuation.
fn take_any_content(s: &str, escape: char) -> (&str, &str) {
  // the escape character is ascii, so this jumps between the bytes that could end
  // the content instead of going through it char by char
  let bytes = s.as_bytes();
  let mut start = 0;
  while let Some(pos) = memchr::memchr3(b'\n', b'\r', escape as u8, &bytes[start..]) {
    let i = start + pos;
    if bytes[i] != escape as u8 || is_line_continuation_at(s, i, escape) {
      return (&s[i..], &s[..i]);
    }
    start = i + 1;
  }
  ("", s)
}

/// Resolves escapes in an unquoted value (e.g. `Rex\ The\ Dog` -> `Rex The
/// Dog`): the escape character drops out and the following character is kept
/// verbatim. A value with nothing to resolve borrows from the input, and
/// otherwise it's built in the arena.
fn unescape<'a>(bump: &'a Bump, s: &'a str, escape: char) -> &'a str {
  if !s.contains(escape) {
    return s;
  }

  let mut result = BumpString::with_capacity_in(s.len(), bump);
  let mut chars = s.chars();
  while let Some(c) = chars.next() {
    if c == escape {
      match chars.next() {
        Some(next) => result.push(next),
        None => result.push(escape),
      }
    } else {
      result.push(c);
    }
  }
  result.into_bump_str()
}

/// Removes the surrounding quotes from a quoted string and resolves escape
/// sequences, mirroring the `enquote` crate closely enough for Dockerfiles. The
/// caller guarantees `s` begins and ends with an ASCII quote character. A
/// string with no escape sequences borrows its content from the input, and
/// otherwise it's built in the arena.
fn unquote<'a>(bump: &'a Bump, s: &'a str) -> &'a str {
  if s.len() < 2 {
    return "";
  }
  let inner = &s[1..s.len() - 1]; // quotes are ASCII, so this is char-safe
  if !inner.contains('\\') {
    return inner;
  }

  let mut result = BumpString::with_capacity_in(inner.len(), bump);
  let mut iter = inner.chars();
  while let Some(c) = iter.next() {
    if c != '\\' {
      result.push(c);
      continue;
    }
    match iter.next() {
      Some('n') => result.push('\n'),
      Some('t') => result.push('\t'),
      Some('r') => result.push('\r'),
      Some('b') => result.push('\u{0008}'),
      Some('f') => result.push('\u{000C}'),
      Some('\\') => result.push('\\'),
      Some('"') => result.push('"'),
      Some('\'') => result.push('\''),
      Some('`') => result.push('`'),
      Some('\n') => {} // escaped newline collapses
      Some('u') => push_unicode_escape(&mut result, &mut iter, 4),
      Some('U') => push_unicode_escape(&mut result, &mut iter, 8),
      Some(other) => {
        result.push('\\');
        result.push(other);
      }
      None => result.push('\\'),
    }
  }
  result.into_bump_str()
}

/// Reads `digits` hex characters and pushes the corresponding `char`. On any
/// malformed sequence the bytes are emitted literally (matching `enquote`'s
/// lenient fallback rather than failing the parse).
fn push_unicode_escape(result: &mut BumpString, iter: &mut std::str::Chars, digits: usize) {
  let marker = if digits == 4 { 'u' } else { 'U' };
  // the hex digits are ascii, so they're a slice of the remaining text
  let remaining = iter.as_str();
  let mut hex = "";
  for i in 0..digits {
    match iter.next() {
      Some(c) if c.is_ascii_hexdigit() => hex = &remaining[..i + 1],
      other => {
        // not a valid escape — emit what we consumed verbatim
        result.push('\\');
        result.push(marker);
        result.push_str(hex);
        if let Some(c) = other {
          result.push(c);
        }
        return;
      }
    }
  }
  match u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
    Some(c) => result.push(c),
    None => {
      result.push('\\');
      result.push(marker);
      result.push_str(hex);
    }
  }
}

fn fail(message: &'static str) -> ParseErrorFailureError {
  ParseErrorFailureError::new(message)
}

fn snippet(s: &str) -> String {
  match s.char_indices().nth(40) {
    Some((i, _)) => s[..i].to_string(),
    None => s.to_string(),
  }
}

#[cfg(test)]
mod test {
  use super::*;

  /// Spans are recovered from `&str` pointers, so inputs that consume to the end
  /// of the buffer (no trailing newline) must not panic.
  #[test]
  fn parses_without_trailing_newline() {
    let cases = [
      "FROM alpine",
      "FROM alpine:3.10 AS build",
      "FROM --platform=linux/amd64 node",
      "RUN echo hi",
      "RUN echo foo \\\n  # comment",
      "RUN \\\n  #only a comment",
      "CMD [\"a\", \"b\"]",
      "CMD [\"a\"",
      "EXPOSE 80",
      "ARG VERSION",
      "ARG VERSION=latest",
      "ENV A=B",
      "ENV A B",
      "ENV A=b\\ c",
      "LABEL a=b",
      "COPY a b",
      "SHELL [\"a\", \"b\"]",
      "SHELL not-an-array",
      "ONBUILD RUN echo hi",
      "ONBUILD",
      "HEALTHCHECK --interval=30s CMD curl",
      "HEALTHCHECK NONE",
      "HEALTHCHECK",
      "RUN <<EOF\nbody\nEOF",
      "RUN <<EOF\nbody",
      "COPY <<EOF /dest\nbody\nEOF",
      "",
      "   ",
      "# just a comment",
    ];
    let bump = Bump::new();
    for case in cases {
      let result = Dockerfile::parse(case, &bump);
      // must not panic; parse may legitimately error for some, but spans of any
      // produced instructions must stay within the input
      if let Ok(file) = result {
        for instruction in file.instructions {
          let span = instruction.span();
          assert!(span.end <= case.len(), "span out of range for {case:?}: {span:?}");
          assert!(span.start <= span.end, "inverted span for {case:?}: {span:?}");
        }
      }
    }
  }

  #[test]
  fn unquotes_unicode_escapes() {
    let bump = Bump::new();
    let unquote = |s| unquote(&bump, s);
    assert_eq!(unquote(r#""café""#), "café");
    assert_eq!(unquote(r#""\U0001F600""#), "😀");
    assert_eq!(unquote(r#""a\tb\nc""#), "a\tb\nc");
    // malformed escapes are emitted verbatim rather than failing
    assert_eq!(unquote(r#""\u12""#), r"\u12");
    assert_eq!(unquote(r#""plain""#), "plain");
  }

  #[test]
  fn detects_heredoc_delimiters() {
    let bump = Bump::new();
    let find_heredoc_delimiters = |s| find_heredoc_delimiters(&bump, s);
    let one = |s| {
      let d = find_heredoc_delimiters(s);
      assert_eq!(d.len(), 1, "{s:?}");
      (d[0].word.to_string(), d[0].strip_tabs)
    };
    assert_eq!(one("RUN <<EOF"), ("EOF".to_string(), false));
    assert_eq!(one("RUN <<-EOF"), ("EOF".to_string(), true));
    assert_eq!(one("RUN <<'EOF'"), ("EOF".to_string(), false));
    assert_eq!(one("RUN <<\"EOF\""), ("EOF".to_string(), false));
    assert_eq!(one("RUN python3 <<END"), ("END".to_string(), false));
    assert_eq!(one("RUN cat 2<<EOF"), ("EOF".to_string(), false));
    assert_eq!(one("COPY <<robots.txt /usr/share/"), ("robots.txt".to_string(), false));
    assert_eq!(one("RUN <<1EOF"), ("1EOF".to_string(), false));
    assert_eq!(one("RUN <<E-O.F"), ("E-O.F".to_string(), false));
    assert_eq!(one("RUN <<'my doc'"), ("my doc".to_string(), false));
    assert_eq!(one("RUN <<E\"OF\""), ("EOF".to_string(), false));
    assert_eq!(find_heredoc_delimiters("RUN <<A <<B").len(), 2);
    // not heredocs
    assert!(find_heredoc_delimiters("RUN echo $((1<<2))").is_empty());
    assert!(find_heredoc_delimiters("RUN cat <<<EOF").is_empty());
    assert!(find_heredoc_delimiters("RUN echo a >> b").is_empty());
    assert!(find_heredoc_delimiters("RUN echo hi").is_empty());
    assert!(find_heredoc_delimiters("RUN echo << EOF").is_empty());
    assert!(find_heredoc_delimiters("RUN echo \"a <<EOF\"").is_empty());
    assert!(find_heredoc_delimiters("RUN <<'EOF").is_empty());
  }

  #[test]
  fn parses_heredoc_body_verbatim() {
    let bump = Bump::new();
    let file = Dockerfile::parse("RUN <<EOF\n  indented\n\nblank above\nEOF\n", &bump).unwrap();
    match &file.instructions[0] {
      Instruction::Heredoc(h) => {
        assert_eq!(h.body, "  indented\n\nblank above\nEOF");
        assert!(matches!(h.instruction, Instruction::Run(_)));
      }
      other => panic!("expected heredoc, got {other:?}"),
    }
  }

  #[test]
  fn tab_indented_closing_delimiter_for_dash_form() {
    let bump = Bump::new();
    let file = Dockerfile::parse("RUN <<-EOF\n\tline\n\tEOF\n", &bump).unwrap();
    assert!(matches!(&file.instructions[0], Instruction::Heredoc(_)));
  }

  #[test]
  fn keeps_comment_after_run_continuation() {
    // a comment right after `RUN \` must not be discarded (#12): it becomes the
    // leading component of the breakable shell string
    let bump = Bump::new();
    let file = Dockerfile::parse("RUN \\\n# note\necho hi\n", &bump).unwrap();
    match &file.instructions[0] {
      Instruction::Run(run) => match &run.expr {
        ShellOrExecExpr::Shell(b) => {
          assert!(matches!(b.components.first(), Some(BreakableStringComponent::Comment(c)) if c.content == "# note"));
        }
        other => panic!("expected shell, got {other:?}"),
      },
      other => panic!("expected run, got {other:?}"),
    }
  }

  #[test]
  fn unterminated_heredoc_is_left_unwrapped() {
    // a `<<` whose delimiter never closes must not swallow the file or panic;
    // the instruction is left unwrapped (and the body lines parse on their own)
    let bump = Bump::new();
    let file = Dockerfile::parse("RUN <<EOF\nno closing delimiter\n", &bump).unwrap();
    assert!(!matches!(&file.instructions[0], Instruction::Heredoc(_)));
  }
}
