//! One script on disk: the statements in it found by the identifier each
//! names, and a statement added to its end.
//!
//! **One line is one statement**, whatever its values hold
//! ([`crate::statement`]), and a line is a statement once the newline that
//! ends it is there. What a writer that died left at the end is closed off
//! by a newline before the next statement, and a line that is no statement
//! hides no other.
//!
//! **One writer at a time**, of this process or another: the script is held
//! by the operating system's lock while a statement is looked for and added.
//! What a statement was added for is answered once the script is synced.
//!
//! **Read once**: where each identifier's statement begins is kept, and only
//! what has been added since is read before the next question.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

use archive::whole;
use file::synced;
use xcore::spent::{on_io, on_sync};

use crate::statement::Statement;

/// One script, and what has been read of it.
#[derive(Debug)]
pub(crate) struct Script {
    path: PathBuf,
    data_type: String,
    /// How far it is read: past the newline of the last whole line.
    read: u64,
    /// Where the statement of each identifier begins: the first, which none
    /// after it takes the place of.
    held: HashMap<String, u64>,
    lines: u64,
    /// The first line that is no statement, by its number, and why.
    unread: Option<(u64, String)>,
}

impl Script {
    /// The script at `path`, which keeps the items of `data_type`.
    pub(crate) fn new(path: PathBuf, data_type: String) -> Self {
        Self {
            path,
            data_type,
            read: 0,
            held: HashMap::new(),
            lines: 0,
            unread: None,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The first line that is no statement, by its number, and why.
    pub(crate) const fn unread(&self) -> Option<&(u64, String)> {
        self.unread.as_ref()
    }

    /// `statement` at the end of the script and on disk, or the one its
    /// identifier has there already, on disk too, and nothing added.
    pub(crate) fn add(&mut self, statement: &Statement) -> io::Result<Option<Statement>> {
        let mut file = on_io(|| self.held_to_write())?;
        self.read_on(&file)?;
        if file.metadata()?.len() > self.read {
            on_io(|| file.write_all(b"\n"))?;
            self.read_on(&file)?;
        }
        let there = self.find(&file, &statement.identifier)?;
        if there.is_none() {
            let mut line = statement.to_sql();
            line.push('\n');
            on_io(|| file.write_all(line.as_bytes()))?;
        }
        // One found is synced too: whoever wrote it may have died before it
        // was. The name with it, which the first statement makes.
        on_sync(|| file.sync_all())?;
        on_sync(|| synced::directory(&self.path))?;
        Ok(there)
    }

    /// The statement `identifier` has in the script; nothing is created.
    pub(crate) fn get(&mut self, identifier: &str) -> io::Result<Option<Statement>> {
        let file = on_io(|| {
            let file = File::open(&self.path)?;
            file.lock_shared()?;
            Ok::<_, io::Error>(file)
        })?;
        self.read_on(&file)?;
        self.find(&file, identifier)
    }

    /// The script held by this writer alone, made where it is not there.
    fn held_to_write(&self) -> io::Result<File> {
        let open = || {
            File::options()
                .create(true)
                .read(true)
                .append(true)
                .open(&self.path)
        };
        let file = match (open(), self.path.parent()) {
            (Err(missing), Some(folder)) if missing.kind() == io::ErrorKind::NotFound => {
                whole::directories(folder)?;
                open()?
            }
            (opened, _) => opened?,
        };
        file.lock()?;
        Ok(file)
    }

    /// Every whole line of `file` not read yet, read. A script shorter than
    /// what was read of it is another, read from its beginning.
    fn read_on(&mut self, file: &File) -> io::Result<()> {
        if file.metadata()?.len() < self.read {
            (self.read, self.lines, self.unread) = (0, 0, None);
            self.held.clear();
        }
        let mut lines = from(file, self.read)?;
        let mut line = Vec::new();
        while on_io(|| lines.read_until(b'\n', &mut line))? > 0 && line.ends_with(b"\n") {
            let begins = self.read;
            self.read += u64::try_from(line.len()).unwrap_or(u64::MAX);
            self.lines += 1;
            match read(&line) {
                Ok(Some(statement)) if statement.data_type == self.data_type => {
                    self.held.entry(statement.identifier).or_insert(begins);
                }
                Ok(_) => {}
                Err(reason) => {
                    self.unread.get_or_insert((self.lines, reason));
                }
            }
            line.clear();
        }
        Ok(())
    }

    /// The statement of `identifier`, read where it begins in `file`.
    fn find(&self, file: &File, identifier: &str) -> io::Result<Option<Statement>> {
        let Some(begins) = self.held.get(identifier) else {
            return Ok(None);
        };
        let mut line = Vec::new();
        on_io(|| from(file, *begins)?.read_until(b'\n', &mut line))?;
        match read(&line) {
            Ok(Some(statement)) if statement.identifier == identifier => Ok(Some(statement)),
            _ => Err(io::Error::other(
                "the script is not the one its statements were found in",
            )),
        }
    }
}

/// `file` read from `start` on.
fn from(file: &File, start: u64) -> io::Result<BufReader<&File>> {
    let mut file = file;
    file.seek(SeekFrom::Start(start))?;
    Ok(BufReader::new(file))
}

/// The statement `line` is, `None` where it is blank, or why it is none.
fn read(line: &[u8]) -> Result<Option<Statement>, String> {
    let line = std::str::from_utf8(line).map_err(|cause| cause.to_string())?;
    if line.trim().is_empty() {
        return Ok(None);
    }
    Statement::parse(line)
        .map(Some)
        .map_err(|reason| reason.to_string())
}
