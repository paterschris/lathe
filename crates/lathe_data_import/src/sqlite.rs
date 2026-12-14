use super::LATHE_ONLY_MIGRATIONS;
use anyhow::{Result, anyhow, bail};
use libsqlite3_sys::*;
use std::{
    ffi::{CStr, CString},
    path::Path,
    ptr,
    time::Duration,
};

const BUSY_TIMEOUT_MILLISECONDS: i32 = 5000;
const BACKUP_BUSY_RETRIES: u32 = 20;

pub enum OpenMode {
    ReadOnly,
    ReadWrite,
    ReadWriteCreate,
}

pub struct Database {
    handle: *mut sqlite3,
}

impl Database {
    pub fn open(path: &Path, mode: OpenMode) -> Result<Self> {
        let flags = match mode {
            OpenMode::ReadOnly => SQLITE_OPEN_READONLY,
            OpenMode::ReadWrite => SQLITE_OPEN_READWRITE,
            OpenMode::ReadWriteCreate => SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE,
        } | SQLITE_OPEN_NOMUTEX;
        let path_string = CString::new(path.to_string_lossy().as_bytes())?;
        let mut handle = ptr::null_mut();
        // SAFETY: valid path and out-pointer. The handle is closed in Drop
        // even when opening fails, as SQLite requires.
        let result =
            unsafe { sqlite3_open_v2(path_string.as_ptr(), &mut handle, flags, ptr::null()) };
        let database = Self { handle };
        if result != SQLITE_OK {
            bail!("opening {}: {}", path.display(), database.error_message());
        }
        // SAFETY: the handle is open.
        unsafe { sqlite3_busy_timeout(handle, BUSY_TIMEOUT_MILLISECONDS) };
        Ok(database)
    }

    fn error_message(&self) -> String {
        if self.handle.is_null() {
            return "out of memory".to_string();
        }
        // SAFETY: the handle is valid, and the message is valid until the
        // next call on it.
        unsafe { CStr::from_ptr(sqlite3_errmsg(self.handle)) }
            .to_string_lossy()
            .into_owned()
    }

    pub fn execute(&self, sql: &str) -> Result<()> {
        let sql_string = CString::new(sql)?;
        // SAFETY: valid handle and SQL; no callback.
        let result = unsafe {
            sqlite3_exec(
                self.handle,
                sql_string.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if result != SQLITE_OK {
            bail!("{sql}: {}", self.error_message());
        }
        Ok(())
    }

    pub fn backup_to(&self, destination: &Database) -> Result<()> {
        let main = CString::new("main")?;
        // SAFETY: both handles are open; the backup is finished below.
        let backup = unsafe {
            sqlite3_backup_init(
                destination.handle,
                main.as_ptr(),
                self.handle,
                main.as_ptr(),
            )
        };
        if backup.is_null() {
            bail!("starting backup: {}", destination.error_message());
        }
        let mut retries = 0;
        let step_result = loop {
            // SAFETY: `backup` is valid until finished.
            let result = unsafe { sqlite3_backup_step(backup, -1) };
            if (result == SQLITE_BUSY || result == SQLITE_LOCKED) && retries < BACKUP_BUSY_RETRIES {
                retries += 1;
                std::thread::sleep(Duration::from_millis(250));
                continue;
            }
            break result;
        };
        // SAFETY: finishes the backup started above.
        let finish_result = unsafe { sqlite3_backup_finish(backup) };
        if step_result != SQLITE_DONE {
            bail!("backup failed: {}", self.error_message());
        }
        if finish_result != SQLITE_OK {
            bail!("backup failed: {}", destination.error_message());
        }
        Ok(())
    }

    pub fn query(&self, sql: &str, mut each_row: impl FnMut(&Row)) -> Result<()> {
        let sql_string = CString::new(sql)?;
        let mut statement = ptr::null_mut();
        // SAFETY: valid handle, SQL and out-pointer.
        let result = unsafe {
            sqlite3_prepare_v2(
                self.handle,
                sql_string.as_ptr(),
                -1,
                &mut statement,
                ptr::null_mut(),
            )
        };
        if result != SQLITE_OK {
            bail!("{sql}: {}", self.error_message());
        }
        let outcome = loop {
            // SAFETY: the statement is valid until finalized.
            match unsafe { sqlite3_step(statement) } {
                SQLITE_ROW => each_row(&Row { statement }),
                SQLITE_DONE => break Ok(()),
                _ => break Err(anyhow!("{sql}: {}", self.error_message())),
            }
        };
        // SAFETY: finalizes the statement prepared above.
        unsafe { sqlite3_finalize(statement) };
        outcome
    }

    pub fn has_table(&self, name: &str) -> Result<bool> {
        let mut found = false;
        self.query(
            &format!("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = '{name}'"),
            |_| found = true,
        )?;
        Ok(found)
    }

    /// `(domain, step)` of every stored migration Lathe added, in
    /// ascending step order per domain.
    pub fn lathe_only_migration_rows(&self) -> Result<Vec<(&'static str, i64)>> {
        let mut rows = Vec::new();
        for (domain, fragment) in LATHE_ONLY_MIGRATIONS {
            self.query(
                &format!(
                    "SELECT step, migration FROM migrations WHERE domain = '{domain}' ORDER BY step"
                ),
                |row| {
                    let normalized = row.text(1).split_whitespace().collect::<Vec<_>>().join(" ");
                    if normalized.contains(fragment) {
                        rows.push((*domain, row.integer(0)));
                    }
                },
            )?;
        }
        Ok(rows)
    }

    pub fn steps_after(&self, domain: &str, step: i64) -> Result<Vec<i64>> {
        let mut steps = Vec::new();
        self.query(
            &format!(
                "SELECT step FROM migrations WHERE domain = '{domain}' AND step > {step} ORDER BY step"
            ),
            |row| steps.push(row.integer(0)),
        )?;
        Ok(steps)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        // SAFETY: closing a valid or null handle is allowed.
        unsafe { sqlite3_close(self.handle) };
    }
}

pub struct Row {
    statement: *mut sqlite3_stmt,
}

impl Row {
    pub fn integer(&self, column: i32) -> i64 {
        // SAFETY: the statement is on a row.
        unsafe { sqlite3_column_int64(self.statement, column) }
    }

    pub fn text(&self, column: i32) -> String {
        // SAFETY: the statement is on a row; a NULL column returns null.
        let text = unsafe { sqlite3_column_text(self.statement, column) };
        if text.is_null() {
            return String::new();
        }
        // SAFETY: SQLite returns a NUL-terminated string valid until the
        // next step.
        unsafe { CStr::from_ptr(text.cast()) }
            .to_string_lossy()
            .into_owned()
    }
}
