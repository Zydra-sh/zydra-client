// SPDX-License-Identifier: AGPL-3.0-only
//! Files the desktop offers (`Capability::FILE_OFFER`, an agent's download
//! button): where one goes on this computer, and the download itself. The
//! name is the offer's file name only, cleaned; the folder is always the
//! user's Downloads; an existing file is never overwritten (" (2)" goes
//! before the extension). Bytes go to `NAME.part`, which becomes `NAME`
//! only when the size and the SHA-256 match the offer.

use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use zydra_proto::control::{FileChunk, FileOffer};

/// The user's Downloads folder (XDG's, the OS's), else home.
pub fn downloads() -> PathBuf {
    directories::UserDirs::new().and_then(|dirs| dirs.download_dir().map(Path::to_path_buf).or_else(|| Some(dirs.home_dir().join("Downloads")))).unwrap_or_else(|| PathBuf::from("."))
}

/// Where `name` is saved in `folder`: the name itself, else "stem (2).ext",
/// "stem (3).ext", ... so nothing is overwritten.
pub fn destination(folder: &Path, name: &str) -> PathBuf {
    let name = zydra_agent_ui::text::clean_name(name);
    let first = folder.join(&name);
    if !first.exists() && !part_of(&first).exists() {
        return first;
    }
    let (stem, extension) = match name.rfind('.').filter(|at| *at > 0) {
        Some(at) => (&name[..at], &name[at..]),
        None => (name.as_str(), ""),
    };
    (2..10_000).map(|number| folder.join(format!("{stem} ({number}){extension}"))).find(|path| !path.exists() && !part_of(path).exists()).unwrap_or(first)
}

fn part_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|name| name.to_os_string()).unwrap_or_default();
    name.push(".part");
    path.with_file_name(name)
}

/// An accepted offer on its way.
pub struct Download {
    pub id: u64,
    pub path: PathBuf,
    part: PathBuf,
    file: File,
    size: u64,
    sha256: String,
    written: u64,
    hash: ring::digest::Context,
    /// Renamed into place: there is no part to remove.
    saved: bool,
}

/// Given up, by its connection's end or the client's too: the part goes.
impl Drop for Download {
    fn drop(&mut self) {
        if !self.saved {
            let _ = std::fs::remove_file(&self.part);
        }
    }
}

impl Download {
    /// Starts `offer`'s download to `path` (from [`destination`]).
    pub fn start(offer: &FileOffer, path: PathBuf) -> std::io::Result<Self> {
        if let Some(folder) = path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        let part = part_of(&path);
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(&part)?;
        Ok(Self { id: offer.id, path, part, file, size: offer.size, sha256: offer.sha256.clone(), written: 0, hash: ring::digest::Context::new(&ring::digest::SHA256), saved: false })
    }

    /// One chunk: it must follow the last and stay within the size.
    pub fn chunk(&mut self, chunk: &FileChunk) -> Result<(), String> {
        if chunk.offset != self.written || self.written + chunk.bytes.len() as u64 > self.size {
            return Err("the desktop sent the file out of order".into());
        }
        self.file.write_all(&chunk.bytes).map_err(|error| error.to_string())?;
        self.hash.update(&chunk.bytes);
        self.written += chunk.bytes.len() as u64;
        Ok(())
    }

    /// The last chunk came: the file is renamed into place when its size and
    /// SHA-256 match the offer; else the part goes.
    pub fn finish(mut self) -> Result<PathBuf, String> {
        self.file.flush().map_err(|error| error.to_string())?;
        if self.written != self.size {
            return Err(format!("it ended at {} of {} bytes", self.written, self.size));
        }
        let digest: String = self.hash.clone().finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect();
        if digest != self.sha256 {
            return Err("its SHA-256 isn't the one offered".into());
        }
        std::fs::rename(&self.part, &self.path).map_err(|error| error.to_string())?;
        self.saved = true;
        Ok(std::mem::take(&mut self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(bytes: &[u8]) -> String {
        ring::digest::digest(&ring::digest::SHA256, bytes).as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("zydra-download-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_name_with_a_path_or_controls_lands_as_a_plain_name_and_nothing_is_overwritten() {
        let dir = folder("names");
        assert_eq!(destination(&dir, "report.pdf"), dir.join("report.pdf"));
        std::fs::write(dir.join("report.pdf"), b"old").unwrap();
        assert_eq!(destination(&dir, "report.pdf"), dir.join("report (2).pdf"));
        std::fs::write(dir.join("report (2).pdf"), b"old").unwrap();
        assert_eq!(destination(&dir, "../report.pdf"), dir.join("report (3).pdf"));
        assert_eq!(destination(&dir, "notes"), dir.join("notes"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_saved_file_matches_the_offer_or_is_not_kept() {
        let dir = folder("save");
        let body = b"hello from the agent".to_vec();
        let offer = FileOffer { id: 5, name: "hello.txt".into(), size: body.len() as u64, sha256: sha(&body), source: "this computer".into() };
        let mut download = Download::start(&offer, destination(&dir, &offer.name)).unwrap();
        download.chunk(&FileChunk { id: 5, offset: 0, bytes: body[..5].to_vec() }).unwrap();
        assert!(download.chunk(&FileChunk { id: 5, offset: 0, bytes: body[5..].to_vec() }).is_err(), "out of order");
        download.chunk(&FileChunk { id: 5, offset: 5, bytes: body[5..].to_vec() }).unwrap();
        let saved = download.finish().unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), body);
        assert!(!dir.join("hello.txt.part").exists());
        // A changed byte: nothing is kept.
        let mut download = Download::start(&offer, destination(&dir, &offer.name)).unwrap();
        let mut wrong = body.clone();
        wrong[0] = b'j';
        download.chunk(&FileChunk { id: 5, offset: 0, bytes: wrong }).unwrap();
        assert!(download.finish().unwrap_err().contains("SHA-256"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "only the first save");
        let _ = std::fs::remove_dir_all(dir);
    }
}
