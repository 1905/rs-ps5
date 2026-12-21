//! Just enough MPEG-TS parsing to recognise the container and its video codec.

use std::fs::File;
use std::io::Read;
use std::path::Path;

const PACKET: usize = 188;
const SYNC: u8 = 0x47;
/// How much of a file to search for the program tables before giving up.
const PROBE_BUDGET: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum VideoCodec {
    H264,
    Hevc,
}

/// Whether the file's first two packets carry the MPEG-TS sync byte.
pub(super) fn is_transport_stream(path: &Path) -> bool {
    let mut probe = Vec::with_capacity(PACKET + 1);
    let read =
        File::open(path).and_then(|file| file.take(PACKET as u64 + 1).read_to_end(&mut probe));
    read.is_ok() && probe.len() == PACKET + 1 && probe[0] == SYNC && probe[PACKET] == SYNC
}

/// The codec of the first video stream announced by the stream's program map table.
pub(super) fn video_codec(path: &Path) -> Option<VideoCodec> {
    scan(File::open(path).ok()?.take(PROBE_BUDGET))
}

fn scan(mut reader: impl Read) -> Option<VideoCodec> {
    let mut tables = ProgramTables::default();
    let mut carry = Vec::new();
    let mut chunk = vec![0u8; PACKET * 2048];
    loop {
        let read = reader.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        carry.extend_from_slice(&chunk[..read]);
        let mut at = 0;
        while carry.len() - at >= PACKET {
            if carry[at] != SYNC {
                at += 1; // resync
                continue;
            }
            if let Some(codec) = tables.packet(&carry[at..at + PACKET]) {
                return Some(codec);
            }
            at += PACKET;
        }
        carry.drain(..at);
    }
}

#[derive(Default)]
struct ProgramTables {
    pmt_pid: Option<u16>,
}

impl ProgramTables {
    /// Feeds one 188-byte packet; returns the video codec once a PMT announces one.
    fn packet(&mut self, packet: &[u8]) -> Option<VideoCodec> {
        let starts_section = packet[1] & 0x40 != 0;
        let pid = pid(packet[1], packet[2]);
        let payload_start = match (packet[3] >> 4) & 0x3 {
            1 => 4,
            3 => 5 + usize::from(packet[4]), // skip the adaptation field
            _ => return None,                // no payload
        };
        if !starts_section {
            return None;
        }
        let section = section(packet.get(payload_start..)?)?;
        if pid == 0 {
            if let Some(pmt_pid) = program_map_pid(section) {
                self.pmt_pid = Some(pmt_pid);
            }
            None
        } else if Some(pid) == self.pmt_pid {
            video_stream(section)
        } else {
            None
        }
    }
}

fn pid(high: u8, low: u8) -> u16 {
    (u16::from(high & 0x1F) << 8) | u16::from(low)
}

/// A 12-bit length stored in the low nibble of `high` and all of `low`.
fn length(high: u8, low: u8) -> usize {
    (usize::from(high & 0x0F) << 8) | usize::from(low)
}

/// The PSI section that starts in this payload (after its pointer field), cut to its length.
fn section(payload: &[u8]) -> Option<&[u8]> {
    let start = 1 + usize::from(*payload.first()?);
    let header = payload.get(start..start + 3)?;
    let end = payload.len().min(start + 3 + length(header[1], header[2]));
    Some(&payload[start..end])
}

/// PAT: the PMT PID of the first real program.
fn program_map_pid(pat: &[u8]) -> Option<u16> {
    if pat.len() < 12 {
        return None;
    }
    pat[8..pat.len() - 4]
        .as_chunks::<4>()
        .0
        .iter()
        .find(|entry| entry[0] != 0 || entry[1] != 0)
        .map(|entry| pid(entry[2], entry[3]))
}

/// PMT: the codec of the first H.264 or HEVC elementary stream.
fn video_stream(pmt: &[u8]) -> Option<VideoCodec> {
    if pmt.len() < 16 {
        return None;
    }
    let mut at = 12 + length(pmt[10], pmt[11]);
    while at + 5 <= pmt.len() - 4 {
        match pmt[at] {
            0x1B => return Some(VideoCodec::H264),
            0x24 => return Some(VideoCodec::Hevc),
            _ => at += 5 + length(pmt[at + 3], pmt[at + 4]),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn section(table_id: u8, body: &[u8]) -> Vec<u8> {
        let len = body.len() + 4; // body + CRC
        let mut out = vec![table_id, 0xB0 | (len >> 8) as u8, len as u8];
        out.extend_from_slice(body);
        out.extend([0u8; 4]);
        out
    }

    fn packet(pid: u16, section: &[u8]) -> Vec<u8> {
        let mut out = vec![SYNC, 0x40 | (pid >> 8) as u8, pid as u8, 0x10, 0x00];
        out.extend_from_slice(section);
        out.resize(PACKET, 0xFF);
        out
    }

    fn pat(pmt_pid: u16) -> Vec<u8> {
        let mut body: Vec<u8> = vec![0, 1, 0xC1, 0, 0];
        body.extend([0, 0, 0xE0, 0x10]); // network PID entry, not a program
        body.extend([0, 1, 0xE0 | (pmt_pid >> 8) as u8, pmt_pid as u8]);
        packet(0, &section(0x00, &body))
    }

    fn pmt(pid: u16, streams: &[(u8, u16)]) -> Vec<u8> {
        let mut body: Vec<u8> = vec![0, 1, 0xC1, 0, 0, 0xE1, 0x00, 0xF0, 0x00];
        for &(stream_type, es_pid) in streams {
            body.extend([
                stream_type,
                0xE0 | (es_pid >> 8) as u8,
                es_pid as u8,
                0xF0,
                0x00,
            ]);
        }
        packet(pid, &section(0x02, &body))
    }

    #[test]
    fn finds_the_video_codec_in_the_program_map() {
        let hevc = [pat(0x100), pmt(0x100, &[(0x0F, 0x102), (0x24, 0x101)])].concat();
        assert_eq!(scan(&hevc[..]), Some(VideoCodec::Hevc));

        let h264 = [pat(0x1000), pmt(0x1000, &[(0x1B, 0x101), (0x0F, 0x102)])].concat();
        assert_eq!(scan(&h264[..]), Some(VideoCodec::H264));
    }

    #[test]
    fn resyncs_and_ignores_unrelated_packets() {
        let stream = [
            vec![0x00u8, 0x12, 0x34],
            pmt(0x200, &[(0x24, 0x201)]), // not the announced PMT PID
            pat(0x100),
            pmt(0x100, &[(0x1B, 0x101)]),
        ]
        .concat();
        assert_eq!(scan(&stream[..]), Some(VideoCodec::H264));
    }

    #[test]
    fn reports_nothing_without_a_video_stream() {
        let audio_only = [pat(0x100), pmt(0x100, &[(0x0F, 0x102)])].concat();
        assert_eq!(scan(&audio_only[..]), None);
        assert_eq!(scan(&b"\x00\x00\x00\x18ftypisom"[..]), None);
        assert_eq!(scan(&b""[..]), None);
    }

    #[test]
    fn sniffs_transport_streams_by_their_sync_bytes() {
        let sniff = |bytes: &[u8]| {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            file.write_all(bytes).unwrap();
            is_transport_stream(file.path())
        };
        let stream = [pat(0x100), pmt(0x100, &[(0x1B, 0x101)])].concat();
        assert!(sniff(&stream[..]));
        assert!(!sniff(&stream[..PACKET]));
        assert!(!sniff(
            &[&b"\x00\x00\x00\x18ftypisom"[..], &stream[..]].concat()[..]
        ));
        assert!(!is_transport_stream(Path::new("/nonexistent/clip.ts")));
    }
}
