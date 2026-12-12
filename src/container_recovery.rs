//! Narrow, byte-preserving recovery for ID3-prefixed RIFF/WAVE MP3.
//! Never search for signatures inside arbitrary data; never rewrite source.
use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};
use std::{fs::File, io::{Read, Seek, SeekFrom, Write}, path::Path};

pub const ID: &str = "container-recovery-v1";
const MAX_TAG: u64 = 16 * 1024 * 1024;
const MAX_RIFF: u64 = 512 * 1024 * 1024;
const MAX_CHUNKS: usize = 4096;

#[derive(Clone, Debug, serde::Serialize)]
pub struct Evidence {
    pub improvement_id: &'static str,
    pub method: &'static str,
    pub source_offset: u64,
    pub extracted_bytes: u64,
    pub extracted_sha256: String,
    pub original_decoder_error: String,
}

fn le32(b: &[u8]) -> u64 { u32::from_le_bytes(b.try_into().expect("four bytes")) as u64 }
fn at<const N: usize>(r: &mut (impl Read + Seek), offset: u64) -> Result<[u8; N]> {
    r.seek(SeekFrom::Start(offset))?;
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

/// Return the only admitted RIFF byte range. No arbitrary magic scanning.
/// ID3v2.3/v2.4 without extended flags/footer, exact RIFF bounds, one fmt
/// and data chunk, MPEG Layer III WAVE format (0x0055).
fn inspect(r: &mut (impl Read + Seek), size: u64) -> Result<Option<(u64,u64)>> {
    if size < 30 || size > MAX_TAG + MAX_RIFF + 10 { return Ok(None); }
    let id3 = at::<10>(r,0)?;
    if &id3[..3] != b"ID3" || !matches!(id3[3],3|4) || id3[4] != 0
        || id3[5] != 0 || id3[6..].iter().any(|b| b & 0x80 != 0) { return Ok(None); }
    let tag = id3[6..].iter().fold(0u64,|acc,b| (acc << 7) | u64::from(*b));
    if tag == 0 || tag > MAX_TAG { return Ok(None); }
    let offset = 10 + tag;
    if size - 12 < offset { return Ok(None); }
    let header = at::<12>(r,offset)?;
    if &header[..4] != b"RIFF" || &header[8..] != b"WAVE" { return Ok(None); }
    let len = 8 + le32(&header[4..8]);
    if len < 12 || len > MAX_RIFF || offset + len != size { return Ok(None); }
    let mut pos = offset + 12;
    let mut fmt = false;
    let mut data = false;
    for _ in 0..MAX_CHUNKS {
        if pos == size { return Ok((fmt && data).then_some((offset,len))); }
        if size - pos < 8 { return Ok(None); }
        let chunk = at::<8>(r,pos)?;
        let n = le32(&chunk[4..]);
        let start = pos + 8;
        let next = start + n + (n & 1);
        if next > size { return Ok(None); }
        match &chunk[..4] {
            b"fmt " => {
                if fmt || data || n < 30 || n > 1024 { return Ok(None); }
                let b = at::<30>(r,start)?;
                let word = |i| u16::from_le_bytes([b[i],b[i+1]]);
                if word(0) != 0x55 || !matches!(word(2),1|2) || le32(&b[4..8]) == 0
                    || word(16) < 12 || 18 + u64::from(word(16)) != n { return Ok(None); }
                fmt = true;
            }
            b"data" => {
                if !fmt || data || n < 4 { return Ok(None); }
                let b = at::<4>(r,start)?;
                // MPEG sync, supported version, Layer III, non-reserved
                // bitrate/sample rate. Native decoding still validates audio.
                if b[0] != 0xff || b[1] & 0xe0 != 0xe0 || b[1] & 0x18 == 0x08
                    || b[1] & 0x06 != 0x02 || b[2] >> 4 == 0 || b[2] >> 4 == 15
                    || b[2] & 0x0c == 0x0c { return Ok(None); }
                data = true;
            }
            _ => {}
        }
        pos = next;
    }
    Ok(None)
}

pub struct Recovered {
    // Drop removes the private temporary directory and file.
    _directory: tempfile::TempDir,
    pub path: std::path::PathBuf,
    pub evidence: Evidence,
}

pub fn extract(source: &Path, original_decoder_error: String) -> Result<Option<Recovered>> {
    let mut input = File::open(source).context("Cannot open recovery source")?;
    let metadata = input.metadata()?;
    if !metadata.is_file() { return Ok(None); }
    let Some((offset,len)) = inspect(&mut input,metadata.len())? else { return Ok(None); };
    let directory = tempfile::Builder::new().prefix("essentia-container-").tempdir()?;
    let path = directory.path().join("recovered.wav");
    let mut output = File::options().write(true).create_new(true).open(&path)?;
    input.seek(SeekFrom::Start(offset))?;
    let mut remaining = len;
    let mut digest = Sha256::new();
    let mut buffer = [0u8; 64*1024];
    while remaining > 0 {
        let n = remaining.min(buffer.len() as u64) as usize;
        input.read_exact(&mut buffer[..n])?;
        output.write_all(&buffer[..n])?;
        digest.update(&buffer[..n]);
        remaining -= n as u64;
    }
    output.flush()?;
    drop(output);
    if input.metadata()?.len() != metadata.len() || input.metadata()?.modified()? != metadata.modified()? {
        bail!("Recovery source changed during extraction");
    }
    Ok(Some(Recovered { _directory: directory, path, evidence: Evidence {
        improvement_id: ID, method: "id3_prefixed_riff_wave_mp3",
        source_offset: offset, extracted_bytes: len,
        extracted_sha256: format!("{:x}",digest.finalize()), original_decoder_error,
    }}))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Cursor;
    pub(crate) fn fixture() -> Vec<u8> {
        fn chunk(out: &mut Vec<u8>, id: &[u8;4], data: &[u8]) {
            out.extend(id);
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
            if data.len() % 2 != 0 { out.push(0); }
        }
        let mut wave = b"WAVE".to_vec();
        let mut fmt = [0u8;30];
        fmt[..2].copy_from_slice(&0x55u16.to_le_bytes());
        fmt[2..4].copy_from_slice(&2u16.to_le_bytes());
        fmt[4..8].copy_from_slice(&44100u32.to_le_bytes());
        fmt[16..18].copy_from_slice(&12u16.to_le_bytes());
        chunk(&mut wave,b"fmt ",&fmt);
        chunk(&mut wave,b"fact",&[0;4]);
        chunk(&mut wave,b"data",&[0xff,0xfb,0x90,0x44,0]);
        let mut bytes = b"ID3\x03\x00\x00\x00\x00\x00\x02xxRIFF".to_vec();
        bytes.extend((wave.len() as u32).to_le_bytes());
        bytes.extend(wave);
        bytes
    }
    fn check(bytes:&[u8])->Option<(u64,u64)> {
        inspect(&mut Cursor::new(bytes),bytes.len() as u64).unwrap()
    }
    #[test]
    fn exact_range_only_and_byte_preserving_cleanup() {
        let bytes = fixture();
        assert_eq!(check(&bytes),Some((12,(bytes.len()-12) as u64)));
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("original.mp3");
        std::fs::write(&src,&bytes).unwrap();
        let recovered = extract(&src,"fixture error".into()).unwrap().unwrap();
        let p = recovered.path.clone();
        assert_eq!(std::fs::read(&p).unwrap(),bytes[12..]);
        assert_eq!(recovered.evidence.extracted_sha256,format!("{:x}",Sha256::digest(&bytes[12..])));
        assert_eq!(std::fs::read(&src).unwrap(),bytes);
        drop(recovered);
        assert!(!p.exists());
    }
    #[test]
    fn rejects_wrong_offsets_tags_formats_truncation_and_trailing_bytes() {
        let b = fixture();
        assert_eq!(check(&b[12..]),None);
        for (index,value) in [(5,0x10),(6,0x80),(9,3),(32,1),(24,b'X')] {
            let mut bad = b.clone(); bad[index]=value;
            assert_eq!(check(&bad),None,"byte {index}");
        }
        for n in 0..b.len() { assert_eq!(check(&b[..n]),None); }
        let mut bad = b.clone(); bad.push(0); assert_eq!(check(&bad),None);
    }
}
