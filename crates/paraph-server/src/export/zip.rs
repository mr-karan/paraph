// Uncompressed ZIP32 with UTF-8 filenames and no data descriptors.
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::auth::tokens::hex_encode;
use crate::config::MAX_ATTACHMENT_BYTES;
use crate::store::attachments::{blob_path, sniff_image, Attachment};

pub(crate) const MAX_ZIP_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_ATTACHMENTS: i64 = u16::MAX as i64 - 4;
const END_BYTES: u64 = 22;
const CHUNK_BYTES: usize = 32 * 1024;

#[derive(Debug)]
pub(crate) enum ZipError {
    TooLarge,
    Io(io::Error),
}

impl From<io::Error> for ZipError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

pub(crate) struct Zip {
    entries: Vec<Entry>,
    directory: Vec<u8>,
    offset: u32,
}

struct Entry {
    header: Vec<u8>,
    source: Source,
    size: u32,
}

enum Source {
    Bytes(Vec<u8>),
    Blob(Attachment, PathBuf),
}

impl Zip {
    pub(crate) fn encode_json(value: &impl Serialize) -> Result<Vec<u8>, ZipError> {
        let mut writer = ZipJson::default();
        if let Err(err) = serde_json::to_writer(&mut writer, value) {
            if err.io_error_kind() == Some(io::ErrorKind::FileTooLarge) {
                return Err(ZipError::TooLarge);
            }
            return Err(io::Error::other(err).into());
        }
        Ok(writer.0)
    }

    pub(crate) fn prepare(
        data: impl IntoIterator<Item = (&'static str, Vec<u8>)>,
        attachments: Vec<Attachment>,
        data_dir: &Path,
    ) -> Result<Self, ZipError> {
        let mut sources: Vec<_> = data
            .into_iter()
            .map(|(name, contents)| (name.to_owned(), Source::Bytes(contents)))
            .collect();
        for row in attachments {
            let name = format!(
                "attachments/{}-{}",
                row.id.0,
                super::safe_filename(&row.original_filename)
            );
            let path = blob_path(data_dir, &row.sha256_hex).map_err(io::Error::other)?;
            sources.push((name, Source::Blob(row, path)));
        }

        if sources.len() > usize::from(u16::MAX) {
            return Err(ZipError::TooLarge);
        }
        sources
            .iter()
            .try_fold(END_BYTES, |total, (name, source)| {
                let next = total + 30 + 46 + 2 * name.len() as u64 + u64::from(source.size()?);
                if next > MAX_ZIP_BYTES {
                    return Err(ZipError::TooLarge);
                }
                Ok(next)
            })?;

        let mut zip = Self {
            entries: Vec::with_capacity(sources.len()),
            directory: Vec::new(),
            offset: 0,
        };
        for (name, source) in sources {
            zip.append(&name, source)?;
        }
        zip.finish_directory()?;
        Ok(zip)
    }

    pub(crate) fn len(&self) -> u64 {
        u64::from(self.offset) + self.directory.len() as u64
    }

    pub(crate) fn write(self, out: &mut impl Write) -> io::Result<()> {
        for entry in self.entries {
            out.write_all(&entry.header)?;
            match entry.source {
                Source::Bytes(data) => {
                    for chunk in data.chunks(CHUNK_BYTES) {
                        out.write_all(chunk)?;
                    }
                }
                Source::Blob(_, path) => {
                    let mut file = File::open(path)?.take(u64::from(entry.size));
                    if io::copy(&mut file, out)? != u64::from(entry.size) {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "attachment changed during ZIP export",
                        ));
                    }
                }
            }
        }
        for chunk in self.directory.chunks(CHUNK_BYTES) {
            out.write_all(chunk)?;
        }
        Ok(())
    }

    fn append(&mut self, name: &str, source: Source) -> Result<(), ZipError> {
        let name_len = u16::try_from(name.len()).map_err(|_| ZipError::TooLarge)?;
        let size = source.size()?;
        let crc = source.crc(size)?;

        let mut header = Vec::with_capacity(30 + usize::from(name_len));
        header.write_all(b"PK\x03\x04")?;
        file_info(&mut header, crc, size, name_len)?;
        header.write_all(&0u16.to_le_bytes())?;
        header.write_all(name.as_bytes())?;

        self.directory.write_all(b"PK\x01\x02")?;
        self.directory.write_all(&20u16.to_le_bytes())?;
        file_info(&mut self.directory, crc, size, name_len)?;
        self.directory.write_all(&[0; 12])?;
        self.directory.write_all(&self.offset.to_le_bytes())?;
        self.directory.write_all(name.as_bytes())?;
        self.offset += header.len() as u32 + size;
        self.entries.push(Entry {
            header,
            source,
            size,
        });
        Ok(())
    }

    fn finish_directory(&mut self) -> io::Result<()> {
        let count = self.entries.len() as u16;
        let size = self.directory.len() as u32;
        self.directory.write_all(b"PK\x05\x06")?;
        self.directory.write_all(&[0; 4])?;
        self.directory.write_all(&count.to_le_bytes())?;
        self.directory.write_all(&count.to_le_bytes())?;
        self.directory.write_all(&size.to_le_bytes())?;
        self.directory.write_all(&self.offset.to_le_bytes())?;
        self.directory.write_all(&0u16.to_le_bytes())
    }
}

#[derive(Default)]
struct ZipJson(Vec<u8>);

impl Write for ZipJson {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_ZIP_BYTES as usize - self.0.len() {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Source {
    fn size(&self) -> Result<u32, ZipError> {
        match self {
            Self::Bytes(bytes) => u32::try_from(bytes.len()).map_err(|_| ZipError::TooLarge),
            Self::Blob(row, _) => u32::try_from(row.byte_size)
                .ok()
                .filter(|&size| size as usize <= MAX_ATTACHMENT_BYTES)
                .ok_or_else(|| io::Error::other("invalid attachment size").into()),
        }
    }

    fn crc(&self, size: u32) -> io::Result<u32> {
        let (row, path) = match self {
            Self::Bytes(bytes) => return Ok(!update_crc(u32::MAX, bytes)),
            Self::Blob(row, path) => (row, path),
        };

        let file = File::open(path)?;
        let mut reader = file.take(u64::from(size) + 1);
        let mut prefix = [0; 16];
        let prefix_len = prefix.len().min(size as usize);
        reader.read_exact(&mut prefix[..prefix_len])?;
        if sniff_image(&prefix[..prefix_len]) != Some(&row.mime_type) {
            return Err(io::Error::other(format!(
                "attachment {} has invalid media type",
                row.id.0
            )));
        }

        let mut sha = Sha256::new();
        sha.update(&prefix[..prefix_len]);
        let mut crc = update_crc(u32::MAX, &prefix[..prefix_len]);
        let mut buffer = [0; CHUNK_BYTES];
        loop {
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            sha.update(&buffer[..n]);
            crc = update_crc(crc, &buffer[..n]);
        }
        if reader.limit() != 1 || hex_encode(&sha.finalize()) != row.sha256_hex {
            return Err(io::Error::other(format!(
                "attachment {} failed its size or SHA-256 check",
                row.id.0
            )));
        }
        Ok(!crc)
    }
}

fn file_info(out: &mut Vec<u8>, crc: u32, size: u32, name_len: u16) -> io::Result<()> {
    out.write_all(&20u16.to_le_bytes())?;
    out.write_all(&0x0800u16.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&0u16.to_le_bytes())?;
    out.write_all(&0x21u16.to_le_bytes())?;
    out.write_all(&crc.to_le_bytes())?;
    out.write_all(&size.to_le_bytes())?;
    out.write_all(&size.to_le_bytes())?;
    out.write_all(&name_len.to_le_bytes())
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 0 {
                crc >> 1
            } else {
                (crc >> 1) ^ 0xedb8_8320
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn update_crc(crc: u32, bytes: &[u8]) -> u32 {
    bytes.iter().fold(crc, |crc, &byte| {
        (crc >> 8) ^ CRC_TABLE[((crc as u8) ^ byte) as usize]
    })
}
