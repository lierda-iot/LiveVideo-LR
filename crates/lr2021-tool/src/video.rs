use std::io::{self, Read};

use lr2021_sys::MAX_PAYLOAD;

pub const VIDEO_MAGIC: [u8; 4] = *b"LV21";
pub const VIDEO_VERSION: u8 = 3;
pub const VIDEO_HEADER_SIZE: usize = 32;
pub const VIDEO_DATA_SIZE: usize = MAX_PAYLOAD - VIDEO_HEADER_SIZE;
pub const FLAG_DATA: u8 = 1 << 0;
pub const FLAG_IDLE: u8 = 1 << 1;
pub const FLAG_EOS: u8 = 1 << 2;
pub const FLAG_NAL_END: u8 = 1 << 3;
pub const MAX_NAL_SIZE: usize = 4 * 1024 * 1024;
const MAX_NAL_FRAGMENTS: usize = MAX_NAL_SIZE.div_ceil(VIDEO_DATA_SIZE);
const CHECKSUM_HIGH_OFFSET: usize = 7;
const CHECKSUM_LOW_OFFSET: usize = 31;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFragment {
    pub nal_sequence: u32,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub nal_type: u8,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
pub struct VideoPacket<'a> {
    pub flags: u8,
    pub stream_id: u32,
    pub packet_sequence: u64,
    pub nal_sequence: u32,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub nal_type: u8,
    pub data: &'a [u8],
}

pub fn encode_packet(
    output: &mut [u8; MAX_PAYLOAD],
    stream_id: u32,
    packet_sequence: u64,
    fragment: Option<&VideoFragment>,
    flags: u8,
) {
    output.fill(0);
    output[..4].copy_from_slice(&VIDEO_MAGIC);
    output[4] = VIDEO_VERSION;
    output[5] = flags;
    output[6] = VIDEO_HEADER_SIZE as u8;
    output[8..12].copy_from_slice(&stream_id.to_be_bytes());
    output[12..20].copy_from_slice(&packet_sequence.to_be_bytes());
    if let Some(fragment) = fragment {
        debug_assert!(fragment.data.len() <= VIDEO_DATA_SIZE);
        output[20..24].copy_from_slice(&fragment.nal_sequence.to_be_bytes());
        output[24..26].copy_from_slice(&fragment.fragment_index.to_be_bytes());
        output[26..28].copy_from_slice(&fragment.fragment_count.to_be_bytes());
        output[28..30].copy_from_slice(&(fragment.data.len() as u16).to_be_bytes());
        output[30] = fragment.nal_type;
        output[VIDEO_HEADER_SIZE..VIDEO_HEADER_SIZE + fragment.data.len()]
            .copy_from_slice(&fragment.data);
    }
    let checksum = packet_crc16(output);
    output[CHECKSUM_HIGH_OFFSET] = (checksum >> 8) as u8;
    output[CHECKSUM_LOW_OFFSET] = checksum as u8;
}

pub fn decode_packet(packet: &[u8]) -> Option<VideoPacket<'_>> {
    if packet.len() != MAX_PAYLOAD
        || packet[..4] != VIDEO_MAGIC
        || packet[4] != VIDEO_VERSION
        || packet[6] as usize != VIDEO_HEADER_SIZE
        || !packet_checksum_valid(packet)
    {
        return None;
    }
    let flags = packet[5];
    if flags != FLAG_DATA
        && flags != FLAG_DATA | FLAG_NAL_END
        && flags != FLAG_IDLE
        && flags != FLAG_EOS
    {
        return None;
    }
    let data_length = u16::from_be_bytes(packet[28..30].try_into().ok()?) as usize;
    if data_length > VIDEO_DATA_SIZE || (flags & FLAG_DATA == 0 && data_length != 0) {
        return None;
    }
    let fragment_count = u16::from_be_bytes(packet[26..28].try_into().ok()?);
    let fragment_index = u16::from_be_bytes(packet[24..26].try_into().ok()?);
    if flags & FLAG_DATA != 0 {
        let is_end = flags & FLAG_NAL_END != 0;
        if data_length == 0
            || fragment_index as usize >= MAX_NAL_FRAGMENTS
            || (is_end
                && (fragment_count != fragment_index.saturating_add(1)
                    || fragment_count as usize > MAX_NAL_FRAGMENTS))
            || (!is_end && fragment_count != 0)
        {
            return None;
        }
    }
    Some(VideoPacket {
        flags,
        stream_id: u32::from_be_bytes(packet[8..12].try_into().ok()?),
        packet_sequence: u64::from_be_bytes(packet[12..20].try_into().ok()?),
        nal_sequence: u32::from_be_bytes(packet[20..24].try_into().ok()?),
        fragment_index,
        fragment_count,
        nal_type: packet[30],
        data: &packet[VIDEO_HEADER_SIZE..VIDEO_HEADER_SIZE + data_length],
    })
}

pub fn packet_checksum_valid(packet: &[u8]) -> bool {
    if packet.len() != MAX_PAYLOAD {
        return false;
    }
    let expected = u16::from_be_bytes([packet[CHECKSUM_HIGH_OFFSET], packet[CHECKSUM_LOW_OFFSET]]);
    expected == packet_crc16(packet)
}

fn packet_crc16(packet: &[u8]) -> u16 {
    let mut crc = 0xffff_u16;
    for (index, &byte) in packet.iter().enumerate() {
        let byte = if matches!(index, CHECKSUM_HIGH_OFFSET | CHECKSUM_LOW_OFFSET) {
            0
        } else {
            byte
        };
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

#[cfg(test)]
pub fn fragment_nal(nal: &[u8], nal_sequence: u32) -> io::Result<Vec<VideoFragment>> {
    if nal.is_empty() {
        return Ok(Vec::new());
    }
    if nal.len() > MAX_NAL_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "H.264 NAL is {} bytes; maximum is {MAX_NAL_SIZE}",
                nal.len()
            ),
        ));
    }
    let count = nal.len().div_ceil(VIDEO_DATA_SIZE);
    let count = u16::try_from(count).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "H.264 NAL has too many fragments",
        )
    })?;
    let nal_type = nal[0] & 0x1f;
    Ok(nal
        .chunks(VIDEO_DATA_SIZE)
        .enumerate()
        .map(|(index, data)| VideoFragment {
            nal_sequence,
            fragment_index: index as u16,
            fragment_count: (index + 1 == count as usize).then_some(count).unwrap_or(0),
            nal_type,
            data: data.to_vec(),
        })
        .collect())
}

pub fn fragment_flags(fragment: &VideoFragment) -> u8 {
    FLAG_DATA
        | if fragment.fragment_count != 0 {
            FLAG_NAL_END
        } else {
            0
        }
}

pub struct AnnexBFragmentReader<R> {
    reader: R,
    buffer: Vec<u8>,
    eof: bool,
    in_nal: bool,
    nal_sequence: u32,
    fragment_index: u16,
    nal_type: Option<u8>,
    nal_bytes: usize,
}

impl<R: Read> AnnexBFragmentReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: Vec::with_capacity(16 * 1024),
            eof: false,
            in_nal: false,
            nal_sequence: 0,
            fragment_index: 0,
            nal_type: None,
            nal_bytes: 0,
        }
    }

    pub fn next_fragment(&mut self) -> io::Result<Option<VideoFragment>> {
        loop {
            if !self.in_nal {
                if let Some((start, prefix_len)) = find_start_code(&self.buffer, 0) {
                    self.buffer.drain(..start + prefix_len);
                    self.in_nal = true;
                    self.fragment_index = 0;
                    self.nal_type = None;
                    self.nal_bytes = 0;
                } else if self.eof {
                    self.buffer.clear();
                    return Ok(None);
                } else if self.buffer.len() > 3 {
                    let keep = self.buffer.split_off(self.buffer.len() - 3);
                    self.buffer = keep;
                }
            }

            if self.in_nal {
                if let Some((next, prefix_len)) = find_start_code(&self.buffer, 0) {
                    if next > VIDEO_DATA_SIZE {
                        return self.emit(VIDEO_DATA_SIZE, false).map(Some);
                    }
                    if next == 0 {
                        self.buffer.drain(..prefix_len);
                        continue;
                    }
                    let fragment = self.emit(next, true)?;
                    self.buffer.drain(..prefix_len);
                    self.nal_sequence = self.nal_sequence.wrapping_add(1);
                    self.fragment_index = 0;
                    self.nal_type = None;
                    self.nal_bytes = 0;
                    return Ok(Some(fragment));
                }

                if self.eof {
                    if self.buffer.len() > VIDEO_DATA_SIZE {
                        return self.emit(VIDEO_DATA_SIZE, false).map(Some);
                    }
                    if self.buffer.is_empty() {
                        self.in_nal = false;
                        return Ok(None);
                    }
                    let length = self.buffer.len();
                    let fragment = self.emit(length, true)?;
                    self.in_nal = false;
                    return Ok(Some(fragment));
                }

                // Retain three bytes so a start code split across reads is
                // never emitted as video data. Full payload fragments can be
                // sent before the following NAL has arrived.
                if self.buffer.len() > VIDEO_DATA_SIZE + 3 {
                    return self.emit(VIDEO_DATA_SIZE, false).map(Some);
                }
            }

            let mut chunk = [0_u8; 8192];
            let read = self.reader.read(&mut chunk)?;
            if read == 0 {
                self.eof = true;
            } else {
                self.buffer.extend_from_slice(&chunk[..read]);
            }
        }
    }

    fn emit(&mut self, length: usize, end: bool) -> io::Result<VideoFragment> {
        self.nal_bytes += length;
        if self.nal_bytes > MAX_NAL_SIZE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("H.264 NAL exceeds {MAX_NAL_SIZE} bytes"),
            ));
        }
        let data: Vec<u8> = self.buffer.drain(..length).collect();
        let nal_type = *self.nal_type.get_or_insert(data[0] & 0x1f);
        let fragment_index = self.fragment_index;
        self.fragment_index = self.fragment_index.checked_add(1).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "H.264 NAL has too many fragments",
            )
        })?;
        Ok(VideoFragment {
            nal_sequence: self.nal_sequence,
            fragment_index,
            fragment_count: end.then_some(self.fragment_index).unwrap_or(0),
            nal_type,
            data,
        })
    }
}

#[cfg(test)]
pub struct AnnexBReader<R> {
    reader: R,
    buffer: Vec<u8>,
    eof: bool,
}

#[cfg(test)]
impl<R: Read> AnnexBReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            buffer: Vec::with_capacity(64 * 1024),
            eof: false,
        }
    }

    pub fn next_nal(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            if let Some((start, prefix_len)) = find_start_code(&self.buffer, 0) {
                if start > 0 {
                    self.buffer.drain(..start);
                    continue;
                }
                if let Some((next, _)) = find_start_code(&self.buffer, prefix_len) {
                    let nal = self.buffer[prefix_len..next].to_vec();
                    self.buffer.drain(..next);
                    if nal.is_empty() {
                        continue;
                    }
                    return Ok(Some(nal));
                }
                if self.eof {
                    let nal = self.buffer[prefix_len..].to_vec();
                    self.buffer.clear();
                    return Ok((!nal.is_empty()).then_some(nal));
                }
            } else if self.eof {
                self.buffer.clear();
                return Ok(None);
            } else if self.buffer.len() > 3 {
                let keep = self.buffer.split_off(self.buffer.len() - 3);
                self.buffer = keep;
            }

            if self.buffer.len() > MAX_NAL_SIZE + 4 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("H.264 NAL exceeds {MAX_NAL_SIZE} bytes"),
                ));
            }
            let mut chunk = [0_u8; 8192];
            let read = self.reader.read(&mut chunk)?;
            if read == 0 {
                self.eof = true;
            } else {
                self.buffer.extend_from_slice(&chunk[..read]);
            }
        }
    }
}

fn find_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut index = from;
    while index + 3 <= data.len() {
        if data[index..].starts_with(&[0, 0, 1]) {
            return Some((index, 3));
        }
        if data[index..].starts_with(&[0, 0, 0, 1]) {
            return Some((index, 4));
        }
        index += 1;
    }
    None
}

struct PartialNal {
    sequence: u32,
    next_fragment: u16,
    nal_type: u8,
    data: Vec<u8>,
}

#[derive(Default)]
pub struct NalReassembler {
    current: Option<PartialNal>,
    pub completed: u64,
    pub dropped: u64,
}

impl NalReassembler {
    pub fn push(&mut self, packet: &VideoPacket<'_>) -> Option<Vec<u8>> {
        if packet.flags & FLAG_DATA == 0 {
            return None;
        }

        let same_nal = self
            .current
            .as_ref()
            .is_some_and(|current| current.sequence == packet.nal_sequence);
        if !same_nal {
            if self.current.take().is_some() {
                self.dropped += 1;
            }
            if packet.fragment_index != 0 {
                return None;
            }
            self.current = Some(PartialNal {
                sequence: packet.nal_sequence,
                next_fragment: 0,
                nal_type: packet.nal_type,
                data: Vec::with_capacity(64 * 1024),
            });
        }

        let current = self.current.as_mut()?;
        if packet.fragment_index < current.next_fragment {
            return None;
        }
        if packet.nal_type != current.nal_type
            || packet.fragment_index != current.next_fragment
            || (packet.flags & FLAG_NAL_END != 0
                && packet.fragment_count != current.next_fragment.saturating_add(1))
        {
            self.current = None;
            self.dropped += 1;
            return None;
        }
        current.data.extend_from_slice(packet.data);
        current.next_fragment += 1;
        if packet.flags & FLAG_NAL_END == 0 {
            return None;
        }

        let complete = self.current.take().unwrap();
        let mut annex_b = Vec::with_capacity(4 + complete.data.len());
        annex_b.extend_from_slice(&[0, 0, 0, 1]);
        annex_b.extend_from_slice(&complete.data);
        self.completed += 1;
        Some(annex_b)
    }

    pub fn discard_partial(&mut self) {
        if self.current.take().is_some() {
            self.dropped += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn annex_b_reader_handles_three_and_four_byte_codes_across_reads() {
        struct TinyReader(Cursor<Vec<u8>>);
        impl Read for TinyReader {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                let length = output.len().min(2);
                self.0.read(&mut output[..length])
            }
        }
        let input = vec![0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x65, 3, 4];
        let mut reader = AnnexBReader::new(TinyReader(Cursor::new(input)));
        assert_eq!(reader.next_nal().unwrap(), Some(vec![0x67, 1, 2]));
        assert_eq!(reader.next_nal().unwrap(), Some(vec![0x65, 3, 4]));
        assert_eq!(reader.next_nal().unwrap(), None);
    }

    #[test]
    fn streaming_reader_emits_payload_before_the_next_nal_arrives() {
        struct FirstReadOnly(Option<Vec<u8>>);
        impl Read for FirstReadOnly {
            fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
                let input = self
                    .0
                    .take()
                    .expect("reader requested the next NAL too early");
                output[..input.len()].copy_from_slice(&input);
                Ok(input.len())
            }
        }

        let mut input = vec![0, 0, 0, 1, 0x65];
        input.resize(4 + VIDEO_DATA_SIZE + 4, 0x55);
        let mut reader = AnnexBFragmentReader::new(FirstReadOnly(Some(input)));
        let fragment = reader.next_fragment().unwrap().unwrap();
        assert_eq!(fragment.fragment_index, 0);
        assert_eq!(fragment.fragment_count, 0);
        assert_eq!(fragment.nal_type, 5);
        assert_eq!(fragment.data.len(), VIDEO_DATA_SIZE);
    }

    #[test]
    fn packet_round_trip_preserves_fragment_metadata_and_data() {
        let fragment = VideoFragment {
            nal_sequence: 9,
            fragment_index: 1,
            fragment_count: 0,
            nal_type: 5,
            data: vec![0xA5; VIDEO_DATA_SIZE],
        };
        let mut bytes = [0_u8; MAX_PAYLOAD];
        encode_packet(
            &mut bytes,
            42,
            99,
            Some(&fragment),
            fragment_flags(&fragment),
        );
        let decoded = decode_packet(&bytes).unwrap();
        assert_eq!(decoded.stream_id, 42);
        assert_eq!(decoded.packet_sequence, 99);
        assert_eq!(decoded.nal_sequence, 9);
        assert_eq!(decoded.fragment_index, 1);
        assert_eq!(decoded.fragment_count, 0);
        assert_eq!(decoded.nal_type, 5);
        assert_eq!(decoded.data, fragment.data);
    }

    #[test]
    fn large_nal_fragments_and_reassembles_exactly() {
        let mut nal = vec![0x65];
        nal.extend((0..VIDEO_DATA_SIZE * 3 + 17).map(|index| index as u8));
        let fragments = fragment_nal(&nal, 7).unwrap();
        assert_eq!(fragments.len(), 4);
        let mut reassembler = NalReassembler::default();
        let mut result = None;
        for (packet_sequence, fragment) in fragments.iter().enumerate() {
            let mut bytes = [0_u8; MAX_PAYLOAD];
            encode_packet(
                &mut bytes,
                1,
                packet_sequence as u64,
                Some(fragment),
                fragment_flags(fragment),
            );
            result = reassembler.push(&decode_packet(&bytes).unwrap());
        }
        let mut expected = vec![0, 0, 0, 1];
        expected.extend(nal);
        assert_eq!(result, Some(expected));
        assert_eq!(reassembler.completed, 1);
        assert_eq!(reassembler.dropped, 0);
    }

    #[test]
    fn missing_fragment_drops_only_that_nal() {
        let nal = vec![0x41; VIDEO_DATA_SIZE * 2 + 1];
        let first = fragment_nal(&nal, 10).unwrap();
        let second = fragment_nal(&[0x65, 1, 2], 11).unwrap();
        let mut reassembler = NalReassembler::default();
        for fragment in [&first[0], &first[2], &second[0]] {
            let mut bytes = [0_u8; MAX_PAYLOAD];
            encode_packet(&mut bytes, 1, 0, Some(fragment), fragment_flags(fragment));
            let _ = reassembler.push(&decode_packet(&bytes).unwrap());
        }
        assert_eq!(reassembler.completed, 1);
        assert_eq!(reassembler.dropped, 1);
    }

    #[test]
    fn idle_and_eos_packets_have_no_payload() {
        for flag in [FLAG_IDLE, FLAG_EOS] {
            let mut bytes = [0_u8; MAX_PAYLOAD];
            encode_packet(&mut bytes, 3, 4, None, flag);
            let packet = decode_packet(&bytes).unwrap();
            assert_eq!(packet.flags, flag);
            assert!(packet.data.is_empty());
        }
    }

    #[test]
    fn duplicate_fragment_does_not_discard_partial_nal() {
        let nal = vec![0x41; VIDEO_DATA_SIZE + 1];
        let fragments = fragment_nal(&nal, 12).unwrap();
        let mut packets = Vec::new();
        for fragment in [&fragments[0], &fragments[0], &fragments[1]] {
            let mut bytes = [0_u8; MAX_PAYLOAD];
            encode_packet(
                &mut bytes,
                1,
                packets.len() as u64,
                Some(fragment),
                fragment_flags(fragment),
            );
            packets.push(bytes);
        }
        let mut reassembler = NalReassembler::default();
        let mut result = None;
        for bytes in &packets {
            result = reassembler.push(&decode_packet(bytes).unwrap());
        }
        assert!(result.is_some());
        assert_eq!(reassembler.completed, 1);
        assert_eq!(reassembler.dropped, 0);
    }

    #[test]
    fn malformed_flag_combinations_are_rejected() {
        let mut bytes = [0_u8; MAX_PAYLOAD];
        encode_packet(&mut bytes, 1, 2, None, FLAG_IDLE);
        bytes[5] = FLAG_IDLE | FLAG_EOS;
        let checksum = packet_crc16(&bytes);
        bytes[CHECKSUM_HIGH_OFFSET] = (checksum >> 8) as u8;
        bytes[CHECKSUM_LOW_OFFSET] = checksum as u8;
        assert!(decode_packet(&bytes).is_none());
        bytes[5] = 0;
        let checksum = packet_crc16(&bytes);
        bytes[CHECKSUM_HIGH_OFFSET] = (checksum >> 8) as u8;
        bytes[CHECKSUM_LOW_OFFSET] = checksum as u8;
        assert!(decode_packet(&bytes).is_none());
    }

    #[test]
    fn checksum_rejects_corrupted_sequence_header_and_payload() {
        let fragment = fragment_nal(&[0x65, 1, 2, 3], 1).unwrap().remove(0);
        let mut bytes = [0_u8; MAX_PAYLOAD];
        encode_packet(&mut bytes, 1, 2, Some(&fragment), fragment_flags(&fragment));
        assert!(packet_checksum_valid(&bytes));
        bytes[15] ^= 0x40;
        assert!(!packet_checksum_valid(&bytes));
        assert!(decode_packet(&bytes).is_none());

        encode_packet(&mut bytes, 1, 2, Some(&fragment), fragment_flags(&fragment));
        bytes[VIDEO_HEADER_SIZE + 2] ^= 1;
        assert!(!packet_checksum_valid(&bytes));
        assert!(decode_packet(&bytes).is_none());
    }
}
