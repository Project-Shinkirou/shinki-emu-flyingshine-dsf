use super::PdArchive;
use shinki_emu_sdk::vfs::{self, Entry, Format, ReadCache, ReadOnlyVfs};
use std::{
    io::{ErrorKind, Result},
    path::Path,
    sync::atomic::AtomicBool,
};

struct Browse<F> {
    archive: PdArchive<F>,
    slots: Vec<(String, super::Entry)>,
    cache: ReadCache,
}

pub(crate) fn mount(path: &Path) -> Result<Box<dyn ReadOnlyVfs>> {
    vfs::mount_archives(path, &["pd"], |path| {
        let archive = PdArchive::open(path).map_err(|_| ErrorKind::InvalidData)?;
        browse(archive)
    })
}

pub(crate) fn mount_tree(tree: vfs::abi::FileTreeV1) -> Result<vfs::Vfs> {
    // SAFETY: VfsV1 keeps the borrowed host tree live until this mount closes.
    let tree = unsafe { vfs::FileTreeVfs::new(tree)? };
    tree.mount_archives_recursive(&["pd"], 0, |_, reader| {
        let len = reader.len();
        let archive = PdArchive::from_reader(reader, len).map_err(|_| ErrorKind::InvalidData)?;
        browse(archive)
    })
}

fn browse<F: std::io::Read + std::io::Seek + 'static>(archive: PdArchive<F>) -> Result<vfs::Vfs> {
    let slots = archive
        .entries
        .iter()
        .map(|(name, entry)| (name.replace('\\', "/"), *entry))
        .collect();
    Ok(Box::new(Browse {
        archive,
        slots,
        cache: ReadCache::default(),
    }))
}

fn formats(name: &str) -> Vec<Format> {
    match name.rsplit('.').next() {
        Some("dsf") => vec![Format::Utf8],
        Some("ogg") => vec![Format::Wav],
        _ => vfs::formats_for(name),
    }
}

impl<F: std::io::Read + std::io::Seek> ReadOnlyVfs for Browse<F> {
    fn entries(&self) -> Result<Vec<Entry>> {
        Ok(self
            .slots
            .iter()
            .enumerate()
            .map(|(index, (name, entry))| Entry {
                id: index as u64 + 1,
                path: name.clone(),
                size: entry.size as u64,
                formats: formats(name),
            })
            .collect())
    }

    fn read(&self, id: u64, format: Format, offset: u64, dst: &mut [u8]) -> Result<usize> {
        let index = usize::try_from(id)
            .ok()
            .and_then(|v| v.checked_sub(1))
            .ok_or(ErrorKind::InvalidInput)?;
        let (name, entry) = self.slots.get(index).ok_or(ErrorKind::NotFound)?;
        if format == Format::Raw {
            let count = (entry.size as u64)
                .saturating_sub(offset)
                .min(dst.len() as u64) as usize;
            if count == 0 {
                return Ok(0);
            }
            self.archive
                .read_into(entry, offset as usize, &mut dst[..count])
                .ok_or(ErrorKind::UnexpectedEof)?;
            return Ok(count);
        }
        self.cache.read(id, format, offset, dst, || {
            if entry.size > 64 * 1024 * 1024 {
                return Err(ErrorKind::InvalidData.into());
            }
            let bytes = self
                .archive
                .read_entry(entry)
                .ok_or(ErrorKind::UnexpectedEof)?;
            match format {
                Format::Utf8 if name.ends_with(".dsf") => {
                    Ok(super::decode_text(&bytes, None).into_bytes())
                }
                Format::Wav if name.ends_with(".ogg") => {
                    let (rate, samples) =
                        crate::audio::decode_ogg(&bytes, 340, &AtomicBool::new(false))
                            .ok_or(ErrorKind::InvalidData)?;
                    let pcm: Vec<_> = samples
                        .into_iter()
                        .map(|v| (v * 32768.0).round() as i16)
                        .collect();
                    vfs::wav(rate, 2, &pcm)
                }
                _ => vfs::convert(format, &bytes),
            }
        })
    }
}

#[test]
fn archive_vfs_reads_ranges_and_converts_without_runtime() {
    let dir = std::env::temp_dir().join(format!(
        "{}-vfs-{}",
        env!("CARGO_PKG_NAME"),
        std::process::id()
    ));
    std::fs::create_dir(&dir).unwrap();
    let payload = b"script text";
    let mut pack = b"PackOnly".to_vec();
    pack.resize(0x2c, 0);
    pack.extend(1u32.to_le_bytes());
    pack.extend(0x34u32.to_le_bytes());
    pack.extend(b"scr.dsf");
    pack.resize(0x34 + 0x28, 0);
    pack.extend(0x64u32.to_le_bytes());
    pack.extend((payload.len() as u32).to_le_bytes());
    pack.extend(payload);
    let file = dir.join("script.pd");
    let expected = &payload[..];
    let format = Format::Utf8;

    std::fs::write(&file, &pack).unwrap();
    for source in [&dir, &file] {
        static TABLE: vfs::abi::VfsV1 = shinki_emu_sdk::vfs_table!(mount, mount_tree);
        // SAFETY: the table remains live throughout the fixture session.
        let mounted = unsafe { vfs::Browser::open(TABLE, source) }.unwrap();
        let entries = mounted.entries().unwrap();
        assert_eq!(entries.len(), 2);
        for entry in entries {
            assert!(entry.formats.contains(&format));
            assert_eq!(entry.size, payload.len() as u64);
            let mut data = [0; 16];
            assert_eq!(
                mounted
                    .read(entry.id, Format::Raw, entry.size - 3, &mut data)
                    .unwrap(),
                3
            );
            assert_eq!(&data[..3], &payload[payload.len() - 3..]);
            assert_eq!(
                mounted
                    .read(entry.id, Format::Raw, entry.size, &mut data)
                    .unwrap(),
                0
            );
            let n = mounted.read(entry.id, format, 0, &mut data).unwrap();
            assert!(n >= expected.len());
            assert_eq!(&data[..expected.len()], expected);
            mounted.read(entry.id, format, 1, &mut data[..2]).unwrap();
            assert_eq!(&data[..2], &expected[1..3]);
        }
    }
    assert_eq!(std::fs::read(&file).unwrap(), pack);
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
