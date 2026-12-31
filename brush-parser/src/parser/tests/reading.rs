//! Tests for how input is read.

use std::io::{self, BufReader, Read};

use crate::error::ParseError;
use crate::tokenizer::TokenizerError;
use crate::{Parser, ParserOptions};

/// A reader that only fails.
struct Failing;

impl Read for Failing {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("failed"))
    }
}

#[test]
fn parse_reports_an_error_without_reading_on() {
    const PLENTY: u64 = 1 << 24;

    let too_deep = "${".repeat(100);
    let inputs: [(&[u8], &str, (usize, usize)); 4] = [
        // Only the bytes before the first that isn't valid are taken in.
        (b"echo \xc3\xa9\n\xff\n", "FailedDecoding", (2, 1)),
        (b"echo \xc3(", "FailedDecoding", (1, 6)),
        (b"cat <<;", "MissingHereTag(\";\")", (1, 8)),
        (too_deep.as_bytes(), "ExpansionNestingTooDeep", (1, 67)),
    ];

    for (input, expected_error, expected_position) in inputs {
        // As good as endless, if it were read to its end.
        let endless = io::repeat(b'\n').take(PLENTY);
        let mut reader = BufReader::new(input.chain(endless));

        let result = Parser::new(&mut reader, &ParserOptions::default()).parse_program();

        assert!(
            matches!(
                &result,
                Err(ParseError::Tokenizing { inner, position: Some(position) })
                    if std::format!("{inner:?}") == expected_error
                        && (position.line, position.column) == expected_position
            ),
            "for {input:?}: {result:?}"
        );

        let read = PLENTY - reader.get_ref().get_ref().1.limit();
        assert!(read < 1 << 16, "for {input:?}: read on for {read} bytes");
    }
}

#[test]
fn parse_reports_where_reading_failed() {
    let reader = BufReader::new((&b"echo one\necho \xc3\xa9 "[..]).chain(Failing));
    let result = Parser::new(reader, &ParserOptions::default()).parse_program();

    assert!(
        matches!(
            &result,
            Err(ParseError::Tokenizing {
                inner: TokenizerError::FailedDecoding,
                position: Some(position),
            }) if (position.line, position.column, position.byte_offset) == (2, 8, 17)
        ),
        "{result:?}"
    );
}

#[test]
fn parse_keeps_text_read_in_pieces() {
    let input = "((  é\n))";
    for capacity in 1..=input.len() {
        let reader = BufReader::with_capacity(capacity, input.as_bytes());
        let program = Parser::new(reader, &ParserOptions::default())
            .parse_program()
            .unwrap();
        assert_eq!(
            program.to_string(),
            input,
            "with {capacity} byte(s) at a time"
        );
    }
}
