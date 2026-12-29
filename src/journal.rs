//! The log: on the console if there is one, and in a file that never grows past 4 MB.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const MAX_BYTES: u64 = 1_000_000;
const BACKUPS: u32 = 3;

struct LogFile {
    path: PathBuf,
    file: File,
    size: u64,
}

static FILE: Mutex<Option<LogFile>> = Mutex::new(None);

#[macro_export]
macro_rules! info { ($($arg:tt)*) => { $crate::journal::write("INFO", &format!($($arg)*)) }; }
#[macro_export]
macro_rules! warning { ($($arg:tt)*) => { $crate::journal::write("WARNING", &format!($($arg)*)) }; }
#[macro_export]
macro_rules! error { ($($arg:tt)*) => { $crate::journal::write("ERROR", &format!($($arg)*)) }; }

impl LogFile {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { path: path.to_owned(), file, size })
    }

    fn backup(&self, n: u32) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        if n > 0 {
            name.push(format!(".{n}"));
        }
        name.into()
    }

    fn write(&mut self, line: &str) -> io::Result<()> {
        if self.size + line.len() as u64 > MAX_BYTES {
            // Windows doesn't rename an open file: let go of it first.
            self.file = File::open(std::env::current_exe()?)?;
            for n in (0..BACKUPS).rev() {
                let _ = fs::rename(self.backup(n), self.backup(n + 1));
            }
            *self = Self::open(&self.path)?;
        }
        self.size += line.len() as u64;
        self.file.write_all(line.as_bytes())
    }
}

pub fn log_to_file(path: &Path) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    *crate::lock(&FILE) = Some(LogFile::open(path)?);
    Ok(())
}

pub fn write(level: &str, message: &str) {
    let (date, time) = crate::sys::local_time();
    // Not eprintln!, which panics when the console is gone.
    let _ = writeln!(io::stderr(), "{time} {level:<7} {message}");
    if let Some(log) = crate::lock(&FILE).as_mut() {
        let _ = log.write(&format!("{date} {time} {level:<7} {message}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_three_backups() {
        let path = crate::logwatch::tests::folder("journal").join("rafk.log");
        let mut log = LogFile::open(&path).unwrap();
        for n in 0..6 {
            log.write(&format!("{n}{}\n", "x".repeat(MAX_BYTES as usize / 2 + 1))).unwrap();
        }
        let first = |n| fs::read_to_string(log.backup(n)).unwrap().chars().next().unwrap();
        assert_eq!([first(0), first(1), first(2), first(3)], ['5', '4', '3', '2']);
        assert!(!log.backup(4).exists());
    }
}
