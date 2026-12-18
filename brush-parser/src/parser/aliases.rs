use std::{cell::Cell, collections::HashMap, ops::Range, sync::Arc};

use crate::error::ParseError;
use crate::tokenizer::{Token, TokenEndReason, Tokenizer, TokenizerOptions, Tokens};
use crate::{SourcePosition, ast};

use super::{ParserOptions, parse_result_to_error, peg};

#[derive(Debug)]
struct Expansion<'a> {
    name: &'a str,
    range: Range<usize>,
    check_next: bool,
}

#[derive(Debug)]
pub(crate) struct AliasProbe<'a> {
    aliases: &'a HashMap<String, String>,
    expansions: &'a [Expansion<'a>],
    trailing: &'a [(usize, usize)],
    first: Cell<Option<usize>>,
}

impl AliasProbe<'_> {
    pub(super) fn mark(&self, tokens: &[Token], index: usize, trailing_only: bool) {
        if self.first.get().is_some_and(|first| first <= index)
            || (trailing_only && !self.trailing.iter().any(|&(_, i)| i == index))
        {
            return;
        }
        if let Some(Token::Word(name, loc)) = tokens.get(index)
            && !name.contains(['\\', '\'', '"'])
            && self.aliases.contains_key(name)
            && !self
                .expansions
                .iter()
                .any(|e| e.name == name && e.range.contains(&loc.start.byte_offset))
        {
            self.first.set(Some(index));
        }
    }
}

struct SourceEdit {
    start: usize,
    old_end: usize,
    new_end: usize,
}

impl SourceEdit {
    const fn original_offset(&self, offset: usize) -> usize {
        if offset < self.start {
            offset
        } else if offset < self.new_end {
            self.start
        } else {
            self.old_end + offset - self.new_end
        }
    }
}

pub(super) fn parse(
    input: &str,
    options: &ParserOptions,
    aliases: &HashMap<String, String>,
    line_offset: usize,
) -> Result<ast::Program, ParseError> {
    let mut text = input.to_owned();
    let mut expansions: Vec<Expansion<'_>> = Vec::new();
    let mut edits = Vec::new();
    let tokenizer_options = options.tokenizer_options();
    let mut line_starts = vec![0];
    line_starts.extend(input.match_indices('\n').map(|(i, _)| i + 1));

    loop {
        let (mut tokens, lexer_error) = tokenize(&text, &tokenizer_options, line_offset);
        let trailing: Vec<_> = expansions
            .iter()
            .enumerate()
            .filter(|(_, e)| e.check_next)
            .filter_map(|(expansion_index, e)| {
                tokens
                    .iter()
                    .position(|t| t.location().start.byte_offset >= e.range.end)
                    .map(|token_index| (expansion_index, token_index))
            })
            .collect();
        let probe = AliasProbe {
            aliases,
            expansions: &expansions,
            trailing: &trailing,
            first: Cell::new(None),
        };
        if !edits.is_empty() {
            for token in &mut tokens {
                let span = match token {
                    Token::Operator(_, span) | Token::Word(_, span) => span,
                };
                for position in [&mut span.start, &mut span.end] {
                    map_position(
                        Arc::make_mut(position),
                        input,
                        &line_starts,
                        &edits,
                        line_offset,
                    );
                }
            }
        }
        let parsed = peg::token_parser::program(
            &Tokens {
                tokens: &tokens,
                alias_probe: Some(&probe),
            },
            options,
        );

        let Some(index) = probe.first.get() else {
            return match lexer_error {
                Some(error) => Err(error),
                None => parse_result_to_error(parsed, &tokens),
            };
        };
        let (name, body) = aliases.get_key_value(tokens[index].to_str()).unwrap();
        let loc = tokens[index].location();
        let start = loc.start.byte_offset;
        let end = loc.end.byte_offset;
        for (expansion_index, token_index) in trailing {
            if token_index == index {
                expansions[expansion_index].check_next = false;
            }
        }

        // Keep the alias and the rest of the input from merging into a single word.
        // This separator doesn't make the next word eligible for alias expansion.
        text.replace_range(start..end, &format!("{body} "));
        let new_end = start + body.len() + 1;
        edits.push(SourceEdit {
            start,
            old_end: end,
            new_end,
        });
        for expansion in &mut expansions {
            if expansion.range.end > start {
                expansion.range.end = new_end + expansion.range.end.saturating_sub(end);
            }
        }
        expansions.push(Expansion {
            name,
            range: start..new_end,
            check_next: body.ends_with([' ', '\t']),
        });
    }
}

fn tokenize(
    text: &str,
    options: &TokenizerOptions,
    line_offset: usize,
) -> (Vec<Token>, Option<ParseError>) {
    let mut reader = text.as_bytes();
    let mut tokenizer = Tokenizer::new_at_line(&mut reader, options, line_offset + 1);
    let mut tokens = Vec::new();
    loop {
        match tokenizer.next_token() {
            Ok(result) => {
                if let Some(token) = result.token {
                    tokens.push(token);
                }
                if matches!(result.reason, TokenEndReason::EndOfInput) {
                    return (tokens, None);
                }
            }
            Err(inner) => {
                return (
                    tokens,
                    Some(ParseError::Tokenizing {
                        inner,
                        position: tokenizer.current_location(),
                    }),
                );
            }
        }
    }
}

fn map_position(
    position: &mut SourcePosition,
    input: &str,
    line_starts: &[usize],
    edits: &[SourceEdit],
    line_offset: usize,
) {
    // Keep byte offsets in the expanded text: the grammar uses them to detect
    // adjacent tokens, e.g. the descriptor and operator in 2>&1.
    let original = edits
        .iter()
        .rev()
        .fold(position.byte_offset, |offset, edit| {
            edit.original_offset(offset)
        });
    let line = line_starts.partition_point(|&start| start <= original);
    position.line = line + line_offset;
    if let Some(prefix) = input.get(line_starts[line - 1]..original) {
        position.column = prefix.chars().count() + 1;
    }
}
