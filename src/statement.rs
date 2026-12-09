//! One archived item as one ISO SQL `INSERT`, on one line, written and read
//! without a parser crate: the statement has a fixed shape, and reading it back
//! is a matter of two literal forms — a string with its quotes doubled, and a
//! hex string `X'...'` for the bytes. Both are ISO/IEC 9075, so the script
//! loads into any database an operator has. Both literals are ISO SQL's as
//! `xmip-core-library-sql` writes and reads them (`sql::STANDARD`).

use std::error::Error;
use std::fmt;

use sql::{Literal, STANDARD};

/// The row one statement carries: the four item columns every archive
/// technology shares, `metadata` already encoded to one text, and the moment.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Statement {
    pub(crate) data_type: String,
    pub(crate) identifier: String,
    pub(crate) bytes: Vec<u8>,
    pub(crate) metadata: String,
    pub(crate) archived_at: String,
}

/// Every statement opens the same way; what follows is the five values.
const HEAD: &str =
    "INSERT INTO archive (data_type, identifier, bytes, metadata, archived_at) VALUES (";

/// Why a line of a script is not a statement, each column counted in
/// characters from 1.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Unread<'a> {
    /// The line does not open as [`Statement::to_sql`] writes it.
    NotAnInsert,
    /// `token` was due at `column`.
    Expected { token: &'static str, column: usize },
    /// A string literal was due at `column`.
    NoString { column: usize },
    /// The string literal at `column` never closes.
    OpenString { column: usize },
    /// A hex literal was due at `column`.
    NoHex { column: usize },
    /// The hex literal at `column` never closes or is not whole bytes.
    BadHex { column: usize },
    /// What follows the closing `);`.
    After(&'a str),
}

impl fmt::Display for Unread<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAnInsert => f.write_str("not an INSERT INTO archive statement"),
            Self::Expected { token, column } => {
                write!(f, "expected {token:?} at column {column}")
            }
            Self::NoString { column } => {
                write!(f, "expected a string literal at column {column}")
            }
            Self::OpenString { column } => {
                write!(f, "the string literal at column {column} is not terminated")
            }
            Self::NoHex { column } => write!(f, "expected a hex literal at column {column}"),
            Self::BadHex { column } => write!(
                f,
                "the hex literal at column {column} is not terminated or not whole bytes"
            ),
            Self::After(rest) => write!(f, "text after the statement: {rest:?}"),
        }
    }
}

impl Error for Unread<'_> {}

impl Statement {
    /// The statement as one line of SQL, ending in `;`.
    #[must_use]
    pub(crate) fn to_sql(&self) -> String {
        format!(
            "{HEAD}{}, {}, {}, {}, {});",
            STANDARD.quote_text(&self.data_type),
            STANDARD.quote_text(&self.identifier),
            STANDARD.quote_bytes(&self.bytes),
            STANDARD.quote_text(&self.metadata),
            STANDARD.quote_text(&self.archived_at)
        )
    }

    /// A line of the script back into its statement.
    ///
    /// # Errors
    ///
    /// A line that does not open as [`Statement::to_sql`] writes it, a string
    /// literal left unterminated, a hex literal with an odd digit or an odd
    /// count of them, or anything after the closing `);`.
    pub(crate) fn parse(line: &str) -> Result<Self, Unread<'_>> {
        let line = line.trim();
        let rest = line.strip_prefix(HEAD).ok_or(Unread::NotAnInsert)?;
        let (data_type, rest) = string(line, rest)?;
        let rest = expect(line, rest, ", ")?;
        let (identifier, rest) = string(line, rest)?;
        let rest = expect(line, rest, ", ")?;
        let (bytes, rest) = hex_literal(line, rest)?;
        let rest = expect(line, rest, ", ")?;
        let (metadata, rest) = string(line, rest)?;
        let rest = expect(line, rest, ", ")?;
        let (archived_at, rest) = string(line, rest)?;
        let rest = expect(line, rest, ");")?;
        if !rest.is_empty() {
            return Err(Unread::After(rest));
        }
        Ok(Self {
            data_type,
            identifier,
            bytes,
            metadata,
            archived_at,
        })
    }
}

/// The column of `line`, counted in characters from 1, that `rest` starts at.
fn column(line: &str, rest: &str) -> usize {
    line[..line.len() - rest.len()].chars().count() + 1
}

/// `rest` after `token`, or a refusal naming the column.
fn expect<'a>(line: &str, rest: &'a str, token: &'static str) -> Result<&'a str, Unread<'a>> {
    rest.strip_prefix(token).ok_or_else(|| Unread::Expected {
        token,
        column: column(line, rest),
    })
}

/// A string literal: `'...'` with an embedded quote written twice.
fn string<'a>(line: &str, rest: &'a str) -> Result<(String, &'a str), Unread<'a>> {
    let at = || column(line, rest);
    if !rest.starts_with('\'') {
        return Err(Unread::NoString { column: at() });
    }
    match STANDARD.read_literal(rest) {
        Some((Literal::Text(text), after)) => Ok((text, after)),
        _ => Err(Unread::OpenString { column: at() }),
    }
}

/// A hex string literal: `X'6b...'`.
fn hex_literal<'a>(line: &str, rest: &'a str) -> Result<(Vec<u8>, &'a str), Unread<'a>> {
    let at = || column(line, rest);
    if !rest.starts_with("X'") {
        return Err(Unread::NoHex { column: at() });
    }
    match STANDARD.read_literal(rest) {
        Some((Literal::Bytes(bytes), after)) => Ok((bytes, after)),
        _ => Err(Unread::BadHex { column: at() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::assert_matches;

    fn statement() -> Statement {
        Statement {
            data_type: "json".to_string(),
            identifier: "it's #1".to_string(),
            bytes: b"{\"kept\":true}".to_vec(),
            metadata: "source\u{1f}system-test".to_string(),
            archived_at: "2026-09-09T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn the_statement_is_one_line_of_iso_sql() {
        let sql = statement().to_sql();
        assert_eq!(
            sql,
            "INSERT INTO archive (data_type, identifier, bytes, metadata, archived_at) \
             VALUES ('json', 'it''s #1', X'7b226b657074223a747275657d', \
             'source\u{1f}system-test', '2026-09-09T00:00:00Z');"
        );
        assert!(!sql.contains('\n'));
    }

    #[test]
    fn the_statement_parses_back_to_itself() {
        let sql = statement().to_sql();
        assert_eq!(Statement::parse(&sql).expect("parse"), statement());
    }

    #[test]
    fn empty_bytes_and_empty_metadata_are_kept() {
        let empty = Statement {
            bytes: Vec::new(),
            metadata: String::new(),
            ..statement()
        };
        let sql = empty.to_sql();
        assert!(sql.contains("X'', ''"), "{sql}");
        assert_eq!(Statement::parse(&sql).expect("parse"), empty);
    }

    #[test]
    fn a_line_that_is_not_an_insert_is_refused() {
        let refused = Statement::parse("SELECT 1;").expect_err("not an insert");
        assert_eq!(refused.to_string(), "not an INSERT INTO archive statement");
    }

    #[test]
    fn an_unterminated_string_is_refused() {
        let line = format!("{HEAD}'json', 'open");
        let refused = Statement::parse(&line).expect_err("unterminated");
        assert_eq!(
            refused.to_string(),
            "the string literal at column 91 is not terminated"
        );
    }

    #[test]
    fn each_refusal_names_its_column_and_what_was_due() {
        let line = format!("{HEAD}'json' 'id'");
        let refused = Statement::parse(&line).expect_err("no comma");
        assert_eq!(refused.to_string(), "expected \", \" at column 89");
        let line = format!("{HEAD}'json', 'id', X'', '', ''); x");
        let refused = Statement::parse(&line).expect_err("after the end");
        assert_eq!(refused.to_string(), "text after the statement: \" x\"");
        let line = format!("{HEAD}json");
        let refused = Statement::parse(&line).expect_err("no string");
        assert_eq!(
            refused.to_string(),
            "expected a string literal at column 83"
        );
        let line = format!("{HEAD}'json', 'id', '', '', '');");
        let refused = Statement::parse(&line).expect_err("no hex");
        assert_eq!(refused.to_string(), "expected a hex literal at column 97");
    }

    #[test]
    fn multibyte_text_parses_back_and_a_cut_is_refused_without_panic() {
        let wide = Statement {
            identifier: "Zoë's 名前\u{a0}\u{1f600}".to_string(),
            metadata: "größe\u{3000}é".to_string(),
            ..statement()
        };
        let sql = wide.to_sql();
        assert_eq!(Statement::parse(&sql).expect("parse"), wide);
        for cut in (0..sql.len()).filter(|&at| sql.is_char_boundary(at)) {
            assert_matches!(Statement::parse(&sql[..cut]), Err(_), "{cut}");
        }
        let line = format!("{HEAD}'json',\u{a0}'id', X'', '', '');");
        assert_matches!(Statement::parse(&line), Err(_));
        let line = format!("{HEAD}'json', 'id', X'é', '', '');");
        assert_matches!(Statement::parse(&line), Err(_));
    }

    #[test]
    fn bad_hex_is_refused() {
        let line = format!("{HEAD}'json', 'id', X'zz', '', '');");
        let refused = Statement::parse(&line).expect_err("bad hex");
        assert_eq!(
            refused.to_string(),
            "the hex literal at column 97 is not terminated or not whole bytes"
        );
    }
}
