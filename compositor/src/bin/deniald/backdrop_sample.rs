//! Backdrop samples between the shell and Stagecraft
//! (`docs/protocol/CHANNEL_INVENTORY.md`, "Backdrop samples").
//!
//! The shell sends its whole request list on `denial/backdrop_sample` each
//! time it changes; an empty list stops sampling. Stagecraft samples what
//! lies below each request's surface on frames where it is due, and deniald
//! forwards what it took on `denial/backdrop_sample_state`.
//!
//! Request packet, little-endian: version 1 (`u8`), count (`u8`, at most
//! `MAX_REQUESTS`), then per request 32 bytes: id (`u32`), view id (`i64`),
//! left, top, right, bottom in the view's physical pixels (4 x `f32`),
//! columns and rows (`u8` each, 1 to 8), interval in milliseconds (`u16`).
//!
//! Sample packet: version 1 (`u8`), count (`u8`), then per sample: id
//! (`u32`), columns and rows (`u8` each), and per cell, row by row, linear
//! red, green, blue and coverage (4 x `f32`).

use std::ffi::CStr;
use std::time::Duration;

use denial_stagecraft::backdrop_sample::{
    BackdropSample, BackdropSampleRequest, MAX_GRID, MAX_REQUESTS,
};

pub(super) const CHANNEL: &CStr = c"denial/backdrop_sample";
pub(super) const STATE_CHANNEL: &CStr = c"denial/backdrop_sample_state";

const VERSION: u8 = 1;
const REQUEST_BYTES: usize = 32;

pub(super) fn decode_requests(packet: &[u8]) -> Result<Vec<BackdropSampleRequest>, &'static str> {
    let [version, count, body @ ..] = packet else {
        return Err("backdrop sample request is too short");
    };
    if *version != VERSION {
        return Err("unknown backdrop sample request version");
    }
    let count = usize::from(*count);
    if count > MAX_REQUESTS {
        return Err("too many backdrop sample requests");
    }
    if body.len() != count * REQUEST_BYTES {
        return Err("backdrop sample request length does not match its count");
    }
    let f32_at =
        |bytes: &[u8], at: usize| f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
    body.chunks_exact(REQUEST_BYTES)
        .map(|bytes| {
            let request = BackdropSampleRequest {
                id: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
                view_id: i64::from_le_bytes(bytes[4..12].try_into().unwrap()),
                rect: [
                    f32_at(bytes, 12),
                    f32_at(bytes, 16),
                    f32_at(bytes, 20),
                    f32_at(bytes, 24),
                ],
                columns: bytes[28],
                rows: bytes[29],
                interval: Duration::from_millis(u64::from(u16::from_le_bytes([
                    bytes[30], bytes[31],
                ]))),
            };
            if request.valid() {
                Ok(request)
            } else {
                Err("invalid backdrop sample request")
            }
        })
        .collect()
}

pub(super) fn encode_samples(samples: &[BackdropSample]) -> Vec<u8> {
    let samples = &samples[..samples.len().min(MAX_REQUESTS)];
    let cells: usize = samples.iter().map(|sample| sample.cells.len()).sum();
    let mut packet = Vec::with_capacity(2 + samples.len() * 6 + cells * 16);
    packet.push(VERSION);
    packet.push(samples.len() as u8);
    for sample in samples {
        packet.extend_from_slice(&sample.id.to_le_bytes());
        packet.push(sample.columns.min(MAX_GRID));
        packet.push(sample.rows.min(MAX_GRID));
        let count =
            usize::from(sample.columns.min(MAX_GRID)) * usize::from(sample.rows.min(MAX_GRID));
        for index in 0..count {
            let cell = sample.cells.get(index).copied().unwrap_or([0.0; 4]);
            for value in cell {
                let value = if value.is_finite() { value } else { 0.0 };
                packet.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    packet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request_bytes(id: u32, rect: [f32; 4], columns: u8, rows: u8, interval: u16) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&(-3i64).to_le_bytes());
        for value in rect {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.extend_from_slice(&[columns, rows]);
        bytes.extend_from_slice(&interval.to_le_bytes());
        bytes
    }

    #[test]
    fn requests_decode() {
        let mut packet = vec![VERSION, 2];
        packet.extend(request_bytes(4, [0.0, 0.0, 1080.0, 96.0], 8, 1, 250));
        packet.extend(request_bytes(5, [10.0, 20.0, 30.0, 40.0], 1, 1, 500));
        let requests = decode_requests(&packet).expect("valid");
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].id, 4);
        assert_eq!(requests[0].view_id, -3);
        assert_eq!(requests[0].rect, [0.0, 0.0, 1080.0, 96.0]);
        assert_eq!((requests[0].columns, requests[0].rows), (8, 1));
        assert_eq!(requests[0].interval, Duration::from_millis(250));
        assert_eq!(requests[1].id, 5);
    }

    #[test]
    fn empty_list_stops_sampling() {
        assert_eq!(decode_requests(&[VERSION, 0]), Ok(Vec::new()));
    }

    #[test]
    fn malformed_requests_are_rejected() {
        assert!(decode_requests(&[]).is_err());
        assert!(decode_requests(&[2, 0]).is_err());
        let mut short = vec![VERSION, 1];
        short.extend(&request_bytes(1, [0.0, 0.0, 10.0, 10.0], 1, 1, 100)[..31]);
        assert!(decode_requests(&short).is_err());
        let mut too_fine = vec![VERSION, 1];
        too_fine.extend(request_bytes(1, [0.0, 0.0, 10.0, 10.0], 9, 1, 100));
        assert!(decode_requests(&too_fine).is_err());
        let mut empty_rect = vec![VERSION, 1];
        empty_rect.extend(request_bytes(1, [5.0, 0.0, 5.0, 10.0], 1, 1, 100));
        assert!(decode_requests(&empty_rect).is_err());
        let mut nan = vec![VERSION, 1];
        nan.extend(request_bytes(1, [f32::NAN, 0.0, 5.0, 10.0], 1, 1, 100));
        assert!(decode_requests(&nan).is_err());
        let mut many = vec![VERSION, (MAX_REQUESTS + 1) as u8];
        for id in 0..=MAX_REQUESTS as u32 {
            many.extend(request_bytes(id, [0.0, 0.0, 10.0, 10.0], 1, 1, 100));
        }
        assert!(decode_requests(&many).is_err());
    }

    #[test]
    fn samples_encode_cell_by_cell() {
        let packet = encode_samples(&[BackdropSample {
            id: 7,
            columns: 2,
            rows: 1,
            cells: vec![[0.25, 0.5, 0.75, 1.0], [0.0, 0.0, 0.0, 0.0]],
        }]);
        assert_eq!(packet.len(), 2 + 6 + 2 * 16);
        assert_eq!(&packet[..2], &[VERSION, 1]);
        assert_eq!(u32::from_le_bytes(packet[2..6].try_into().unwrap()), 7);
        assert_eq!(&packet[6..8], &[2, 1]);
        assert_eq!(f32::from_le_bytes(packet[8..12].try_into().unwrap()), 0.25);
        assert_eq!(f32::from_le_bytes(packet[20..24].try_into().unwrap()), 1.0);
    }
}
