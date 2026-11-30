//! Skip repeated source scans only while every watched tree is quiet.
#[cfg(windows)]
mod platform {
    use std::{
        collections::BTreeSet,
        fs,
        os::windows::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            io::AsRawHandle,
        },
        path::{Path, PathBuf},
    };

    #[repr(C)]
    #[derive(Default)]
    struct FileInformation {
        attributes: u32,
        times: [u32; 6],
        volume: u32,
        size: [u32; 2],
        links: u32,
        index: [u32; 2],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FindFirstChangeNotificationW(path: *const u16, subtree: i32, filter: u32) -> isize;
        fn FindCloseChangeNotification(handle: isize) -> i32;
        fn GetFileInformationByHandle(handle: isize, info: *mut FileInformation) -> i32;
        fn WaitForSingleObject(handle: isize, timeout: u32) -> u32;
    }

    struct Watch(isize);
    impl Drop for Watch {
        fn drop(&mut self) {
            unsafe {
                FindCloseChangeNotification(self.0);
            }
        }
    }

    pub struct Watches {
        handles: Vec<Watch>,
        directories: BTreeSet<PathBuf>,
    }
    impl Watches {
        pub fn new(game: &Path) -> Option<Self> {
            let common = game.parent()?;
            let steamapps = common.parent()?;
            let workshop = steamapps.join("workshop/content/262060");
            let existing = workshop.ancestors().find(|p| p.is_dir())?;
            let mut handles = vec![];
            let mut paths = BTreeSet::from([(game, true), (existing, true)]);
            paths.extend(
                game.ancestors()
                    .skip(1)
                    .chain(existing.ancestors().skip(1))
                    .map(|p| (p, false)),
            );
            for (path, recursive) in paths {
                let wide: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                // File/directory names, attributes, size, last write, creation, security.
                let filter = if recursive { 0x15f } else { 0x3 };
                let handle = unsafe {
                    FindFirstChangeNotificationW(wide.as_ptr(), recursive.into(), filter)
                };
                if handle == -1 || handle == 0 {
                    return None;
                }
                handles.push(Watch(handle));
            }
            Some(Self {
                handles,
                directories: BTreeSet::new(),
            })
        }

        pub fn covers_dir(&mut self, path: &Path) -> bool {
            if self.directories.contains(path) {
                return true;
            }
            if path.parent().is_some_and(|p| !self.covers_dir(p)) {
                return false;
            }
            let normal = fs::symlink_metadata(path)
                .is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0);
            if normal {
                self.directories.insert(path.to_path_buf());
            }
            normal
        }

        pub fn covers_file(&mut self, path: &Path) -> bool {
            // Writes through another hard link or across a junction can bypass
            // notifications under this pathname. Use full verification there.
            if !path.parent().is_some_and(|p| self.covers_dir(p)) {
                return false;
            }
            // Query metadata on the link itself without opening file data.
            let Ok(file) = fs::OpenOptions::new()
                .access_mode(0x80)
                .custom_flags(0x0020_0000)
                .open(path)
            else {
                return false;
            };
            let mut info = FileInformation::default();
            let ok =
                unsafe { GetFileInformationByHandle(file.as_raw_handle() as isize, &mut info) };
            ok != 0 && info.attributes & (0x400 | 0x10) == 0 && info.links == 1
        }

        pub fn unchanged(&self) -> bool {
            self.handles
                .iter()
                .all(|watch| unsafe { WaitForSingleObject(watch.0, 0) == 258 })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::{
            fs,
            time::{Duration, Instant},
        };
        #[test]
        fn filesystem_writes_and_directory_replacements_invalidate() {
            let root = std::env::temp_dir().join(format!("dd-watch-{}", std::process::id()));
            let game = root.join("common/game");
            let workshop = root.join("workshop/content/262060");
            fs::create_dir_all(&game).unwrap();
            fs::create_dir_all(&workshop).unwrap();
            let file = workshop.join("rule");
            fs::write(&file, b"A").unwrap();
            let alias = root.join("outside");
            let mut topology = Watches::new(&game).unwrap();
            assert!(topology.covers_file(&file));
            fs::hard_link(&file, &alias).unwrap();
            assert!(!topology.covers_file(&file));
            fs::remove_file(alias).unwrap();
            fs::remove_file(&file).unwrap();
            drop(topology);
            for change in 0..4 {
                let watch = Watches::new(&game).unwrap();
                assert!(watch.unchanged());
                match change {
                    0 => fs::write(&file, b"A").unwrap(),
                    1 => fs::write(&file, b"B").unwrap(),
                    2 => fs::remove_file(&file).unwrap(),
                    _ => fs::rename(&game, root.join("common/replaced")).unwrap(),
                }
                let until = Instant::now() + Duration::from_secs(2);
                while watch.unchanged() && Instant::now() < until {
                    std::thread::yield_now();
                }
                assert!(!watch.unchanged());
            }
            fs::remove_dir(root.join("common/replaced")).unwrap();
            fs::remove_dir(root.join("common")).unwrap();
            fs::remove_dir(workshop).unwrap();
            fs::remove_dir(root.join("workshop/content")).unwrap();
            fs::remove_dir(root.join("workshop")).unwrap();
            fs::remove_dir(root).unwrap();
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub struct Watches;
    impl Watches {
        pub fn new(_: &std::path::Path) -> Option<Self> {
            None
        }
        pub fn unchanged(&self) -> bool {
            false
        }
        pub fn covers_file(&mut self, _: &std::path::Path) -> bool {
            false
        }
        pub fn covers_dir(&mut self, _: &std::path::Path) -> bool {
            false
        }
    }
}
pub(super) use platform::Watches;
