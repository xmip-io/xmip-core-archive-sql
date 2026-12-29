#![forbid(unsafe_code)]

//! SQL script archive: an [`ArchiveStore`] that appends each retained item as
//! one `INSERT` statement to a script, and restores it by reading the script
//! back for the statement that names it.
//!
//! A xmip-core-archive **technology** (repository-model.md): it depends on the
//! archive capability for the [`ArchiveStore`] trait and its item, receipt and
//! error types, never the reverse. One script per data type at
//! `<root>/<data_type>.sql`, what a file name may not hold of the data type
//! percent-encoded, so no two share one; one item is one line of
//! vendor-neutral ISO SQL
//! with the four columns every archive technology shares — `data_type`,
//! `identifier`, `bytes`, `metadata` — and `archived_at`, so an operator loads
//! the script into whatever database is to hand, and this crate reads it
//! without one. The receipt carries the SHA-256 of the bytes, and `restore`
//! checks it. The metadata text, the moment, the claim an item is judged by,
//! the checksum and its check come from the capability — `archive::metadata`,
//! `archive::timestamp`, `archive::named` and `archive::checksum` (ADR-0044;
//! the check since 2026-11-20); the statement itself is this technology's own.
//!
//! The receipt is given once the statement is on disk (`script`). An item is
//! kept once: archived again with the same bytes it answers the same receipt,
//! and with other bytes it is refused (ADR-0040, amendment 2026-11-19).

mod script;
mod statement;

use std::collections::BTreeMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use archive::checksum::{self, sha256_hex};
use archive::named::Claim;
use archive::{ArchiveError, ArchiveItem, ArchiveReceipt, ArchiveStore, metadata, timestamp};
use codec::percent;
use xcore::lock::Locked;

use crate::script::Script;
use crate::statement::Statement;

/// An archive that persists items as `INSERT` statements in scripts rooted at a
/// directory, one script per data type.
#[derive(Debug)]
pub struct SqlScriptArchive {
    root: PathBuf,
    /// What every receipt of this root shares, `sql:///<root>/`, written
    /// once here rather than at each receipt written or read.
    prefix: String,
    /// Each data type's script this archive has been asked of.
    scripts: Mutex<BTreeMap<String, Arc<Mutex<Script>>>>,
}

impl SqlScriptArchive {
    /// An archive writing under `root`; the directory is created on demand and
    /// each script the first time its data type is archived.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let prefix = format!("sql://{}/", net::uri::path_of(&root));
        Self {
            root,
            prefix,
            scripts: Mutex::default(),
        }
    }

    /// The script that keeps the items of `data_type`.
    fn script(&self, data_type: &str) -> Arc<Mutex<Script>> {
        let mut scripts = self.scripts.locked();
        if let Some(script) = scripts.get(data_type) {
            return Arc::clone(script);
        }
        let path = self.root.join(name_of(data_type));
        let script = Arc::new(Mutex::new(Script::new(path, data_type.to_string())));
        scripts.insert(data_type.to_string(), Arc::clone(&script));
        script
    }

    /// The data type and identifier a receipt names, refusing a receipt from
    /// under another root. The script's name is the one its data type is
    /// given, so nothing outside the root is ever read.
    fn target_of<'a>(&self, location: &'a str) -> Result<(String, &'a str), ArchiveError> {
        let rest = location
            .strip_prefix(self.prefix.as_str())
            .ok_or_else(|| ArchiveError {
                message: format!(
                    "{location} is not a receipt of the archive at {}",
                    self.root.display()
                ),
            })?;
        rest.split_once('#')
            .and_then(|(script, identifier)| {
                let data_type = percent::decode(script.strip_suffix(".sql")?);
                (name_of(&data_type) == script).then_some((data_type, identifier))
            })
            .ok_or_else(|| ArchiveError {
                message: format!("{location} does not name a script and an identifier"),
            })
    }
}

/// The script of `data_type`, by name: a name of its own for each.
fn name_of(data_type: &str) -> String {
    format!("{}.sql", percent::encode(data_type, false))
}

impl ArchiveStore for SqlScriptArchive {
    fn archive(&self, item: ArchiveItem) -> Result<ArchiveReceipt, ArchiveError> {
        let location = format!(
            "{}{}#{}",
            self.prefix,
            name_of(&item.data_type),
            item.identifier
        );
        let statement = Statement {
            metadata: metadata::encode(&item.metadata),
            data_type: item.data_type,
            identifier: item.identifier,
            bytes: item.bytes,
            archived_at: timestamp::now(),
        };
        let script = self.script(&statement.data_type);
        let mut script = script.locked();
        let there = script
            .add(&statement)
            .map_err(|cause| at(script.path(), cause))?;
        drop(script);
        let checksum = sha256_hex(&statement.bytes);
        if let Some(there) = there {
            let kept = sha256_hex(&there.bytes);
            claim(&statement, &checksum).against(&claim(&there, &kept), &location)?;
        }
        Ok(ArchiveReceipt {
            location,
            checksum: Some(checksum),
        })
    }

    fn restore(&self, receipt: &ArchiveReceipt) -> Result<ArchiveItem, ArchiveError> {
        let (data_type, identifier) = self.target_of(&receipt.location)?;
        let script = self.script(&data_type);
        let mut script = script.locked();
        let found = script
            .get(identifier)
            .map_err(|cause| at(script.path(), cause))?;
        let unread = script.unread().map_or_else(String::new, |(line, reason)| {
            format!("; line {line} of it is no statement: {reason}")
        });
        drop(script);
        let statement = found.ok_or_else(|| ArchiveError {
            message: format!(
                "no statement for {identifier} in {}{unread}",
                receipt.location
            ),
        })?;
        checksum::verify(receipt, None, &statement.bytes)?;
        Ok(ArchiveItem {
            data_type: statement.data_type,
            identifier: statement.identifier,
            bytes: statement.bytes,
            metadata: metadata::decode(&statement.metadata),
        })
    }
}

/// What `statement`, whose bytes' SHA-256 is `checksum`, claims.
fn claim<'a>(statement: &'a Statement, checksum: &'a str) -> Claim<'a> {
    Claim {
        data_type: &statement.data_type,
        identifier: &statement.identifier,
        checksum,
    }
}

fn at(path: &Path, cause: impl Display) -> ArchiveError {
    ArchiveError {
        message: format!("{}: {cause}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archive::fixture::item;
    use file::temporary::Folder;

    fn scratch(name: &str) -> Folder {
        Folder::new(&format!("archive-sql-{name}"))
    }

    #[test]
    fn an_archived_item_restores_from_its_statement() {
        let root = scratch("roundtrip");
        let store = SqlScriptArchive::new(&*root);
        let original = item("json#1");
        let receipt = store.archive(original.clone()).expect("archive");
        assert!(
            receipt.location.starts_with("sql:///"),
            "{}",
            receipt.location
        );
        assert!(
            receipt.location.ends_with("/json.sql#json#1"),
            "{}",
            receipt.location
        );
        assert_eq!(receipt.checksum, Some(sha256_hex(&original.bytes)));
        let restored = store.restore(&receipt).expect("restore");
        assert_eq!(restored, original, "the script gives the item back");
    }

    #[test]
    fn two_items_share_one_script_and_each_restores() {
        let root = scratch("two");
        let store = SqlScriptArchive::new(&*root);
        let first = store.archive(item("json#1")).expect("first");
        let second = store.archive(item("json#2")).expect("second");
        let script = std::fs::read_to_string(root.join("json.sql")).expect("the script");
        assert_eq!(script.lines().count(), 2, "{script}");
        assert_eq!(store.restore(&first).expect("restore").identifier, "json#1");
        assert_eq!(
            store.restore(&second).expect("restore").identifier,
            "json#2"
        );
    }

    #[test]
    fn multiline_fields_do_not_hide_later_statements() {
        let root = scratch("multiline");
        let store = SqlScriptArchive::new(&*root);
        let original = item("a'\r\nb\nc");
        let first = store.archive(original.clone()).expect("first");
        let next = store.archive(item("later")).expect("next");
        assert_eq!(store.restore(&first).expect("first"), original);
        assert_eq!(store.restore(&next).expect("next"), item("later"));
    }

    #[test]
    fn an_identifier_with_a_quote_round_trips() {
        let root = scratch("quote");
        let store = SqlScriptArchive::new(&*root);
        let original = item("it's 'quoted'");
        let receipt = store.archive(original.clone()).expect("archive");
        let script = std::fs::read_to_string(root.join("json.sql")).expect("the script");
        assert!(script.contains("'it''s ''quoted'''"), "{script}");
        assert_eq!(store.restore(&receipt).expect("restore"), original);
    }

    #[test]
    fn an_archived_item_is_never_written_over_and_again_is_the_same_receipt() {
        let root = scratch("again");
        let store = SqlScriptArchive::new(&*root);
        let first = store.archive(item("json#1")).expect("first");
        // Another store on the same script, as another process has.
        let other = SqlScriptArchive::new(&*root);
        assert_eq!(other.archive(item("json#1")).expect("again"), first);
        let later = ArchiveItem {
            bytes: b"{\"kept\":\"again\"}".to_vec(),
            ..item("json#1")
        };
        let refused = store.archive(later).expect_err("other bytes");
        assert!(refused.message.contains("never written over"), "{refused}");
        assert_eq!(store.restore(&first).expect("restore"), item("json#1"));
        let script = std::fs::read_to_string(root.join("json.sql")).expect("the script");
        assert_eq!(script.lines().count(), 1, "{script}");
    }

    #[test]
    fn two_stores_adding_to_one_script_each_find_what_both_kept() {
        let root = scratch("both");
        let stores = [(); 2].map(|()| SqlScriptArchive::new(&*root));
        let receipts: Vec<ArchiveReceipt> = std::thread::scope(|scope| {
            let adding = [0, 1].map(|which| {
                let store = &stores[which];
                scope.spawn(move || {
                    let one = |at| store.archive(item(&format!("{which}-{at}")));
                    (0..10).map(|at| one(at).expect("archived")).collect()
                })
            });
            let joined = adding.map(|one| one.join().expect("no panic"));
            joined.into_iter().flat_map(|one: Vec<_>| one).collect()
        });
        for receipt in &receipts {
            for store in &stores {
                store.restore(receipt).expect("restored");
            }
        }
        assert_eq!(receipts.len(), 20);
    }

    #[test]
    fn data_types_are_kept_apart_and_each_receipt_restores_its_own() {
        let root = scratch("apart");
        let store = SqlScriptArchive::new(&*root);
        let kept = [
            codec::mime::PLAIN_TEXT,
            "text_plain",
            "JSON",
            "json",
            "",
            "../x",
            "a%2Fb",
        ]
        .map(|name| {
            let mut one = item("same");
            one.data_type = name.to_string();
            one.bytes = name.as_bytes().to_vec();
            (store.archive(one.clone()).expect(name), one)
        });
        for (receipt, one) in &kept {
            assert_eq!(&store.restore(receipt).expect("restore"), one);
        }
        assert!(root.join("text%2Fplain.sql").exists());
    }

    #[test]
    fn a_line_cut_short_or_foreign_hides_no_other_and_the_next_stands_apart() {
        let root = scratch("cut");
        let path = root.join("json.sql");
        let store = SqlScriptArchive::new(&*root);
        let before = store.archive(item("before")).expect("before");
        let mut script = std::fs::read(&path).expect("the script");
        let half = script[..script.len() / 2].to_vec();
        script.extend(b"\xff not text\n");
        script.extend(half);
        std::fs::write(&path, script).expect("cut");
        let after = store.archive(item("after")).expect("after");
        for store in [store, SqlScriptArchive::new(&*root)] {
            assert_eq!(store.restore(&before).expect("before"), item("before"));
            assert_eq!(store.restore(&after).expect("after"), item("after"));
            let gone = ArchiveReceipt {
                location: format!("{}json.sql#gone", store.prefix),
                checksum: None,
            };
            let refused = store.restore(&gone).expect_err("never kept");
            assert!(refused.message.contains("line 2 of it"), "{refused}");
        }
    }

    #[test]
    fn an_unknown_identifier_is_an_error() {
        let root = scratch("unknown");
        let store = SqlScriptArchive::new(&*root);
        store.archive(item("json#1")).expect("archive");
        let receipt = ArchiveReceipt {
            location: format!("{}json.sql#never", store.prefix),
            checksum: None,
        };
        let refused = store.restore(&receipt).expect_err("no such statement");
        assert!(refused.message.contains("never"), "{refused}");
        assert!(refused.message.contains(&receipt.location), "{refused}");
    }

    #[test]
    fn a_missing_script_is_an_error_naming_the_path() {
        let root = scratch("missing");
        let store = SqlScriptArchive::new(&*root);
        let receipt = ArchiveReceipt {
            location: format!("{}csv.sql#x", store.prefix),
            checksum: None,
        };
        let refused = store.restore(&receipt).expect_err("no script");
        let path = root.join("csv.sql");
        assert!(
            refused.message.contains(&path.display().to_string()),
            "{refused}"
        );
    }

    #[test]
    fn a_mismatched_checksum_in_the_receipt_is_refused() {
        let root = scratch("mismatch");
        let store = SqlScriptArchive::new(&*root);
        let mut receipt = store.archive(item("json#1")).expect("archive");
        receipt.checksum = Some("0".repeat(64));
        let refused = store.restore(&receipt).expect_err("the receipt lies");
        assert!(refused.message.contains("checksum mismatch"), "{refused}");
    }

    #[test]
    fn the_script_is_loadable_text() {
        let root = scratch("loadable");
        let store = SqlScriptArchive::new(&*root);
        store.archive(item("json#1")).expect("first");
        store.archive(item("json#2")).expect("second");
        let mut csv = item("csv-1");
        csv.data_type = "csv".to_string();
        store.archive(csv).expect("another data type");
        let script = std::fs::read_to_string(root.join("json.sql")).expect("the script");
        for line in script.lines() {
            assert!(line.starts_with("INSERT INTO archive ("), "{line}");
            assert!(line.ends_with(");"), "{line}");
        }
        assert!(
            std::fs::exists(root.join("csv.sql")).expect("the root is readable"),
            "one script per data type"
        );
    }
}
