//! Host tests. The SIG's conformance bitstreams and their WAV inputs (A2DP 1.4's "SBC
//! Bitstreams" and "SBC Test Files") are not redistributable; the tests that use them read the
//! directory `SBC_CONFORMANCE_DIR` names and pass vacuously without it.

#![allow(clippy::redundant_closure_for_method_calls)]

use std::vec::Vec;

use crate::config::*;
use crate::cosines::*;
use crate::tables::*;
use crate::*;

fn config(mode: ChannelMode, subbands: Subbands, blocks: Blocks, allocation: AllocationMethod, bitpool: u8) -> Config {
    Config { frequency: SamplingFrequency::Hz44100, channel_mode: mode, blocks, subbands, allocation, bitpool }
}

#[test]
fn matrices_match_their_formula() {
    let pi = core::f64::consts::PI;
    let check = |got: i64, want: f64| assert!((got as f64 / f64::from(1 << 29) - want).abs() < 1e-8);
    for (m, analysis, synthesis) in [
        (4usize, ANALYSIS_4.iter().map(|r| r.as_slice()).collect::<Vec<_>>(), SYNTHESIS_4.iter().map(|r| r.as_slice()).collect::<Vec<_>>()),
        (8, ANALYSIS_8.iter().map(|r| r.as_slice()).collect(), SYNTHESIS_8.iter().map(|r| r.as_slice()).collect()),
    ] {
        let mf = m as f64;
        for i in 0..m {
            for k in 0..2 * m {
                check(analysis[i][k], ((i as f64 + 0.5) * (k as f64 - mf / 2.0) * pi / mf).cos());
                check(synthesis[k][i], ((i as f64 + 0.5) * (k as f64 + mf / 2.0) * pi / mf).cos());
            }
        }
    }
}

#[test]
fn prototypes_convert_exactly() {
    for (q, f) in C8.iter().zip(PROTO_8_80.iter()).chain(C4.iter().zip(PROTO_4_40.iter())) {
        assert!((*q as f64 / 2_147_483_648.0 - f).abs() < 1e-9);
    }
}

/// A2DP 1.4 Table 4.7: the recommended settings, their frame lengths and bit rates.
#[test]
fn table_4_7_frame_lengths_and_rates() {
    let rows = [
        (SamplingFrequency::Hz44100, ChannelMode::Mono, 19, 46, 127),
        (SamplingFrequency::Hz48000, ChannelMode::Mono, 18, 44, 132),
        (SamplingFrequency::Hz44100, ChannelMode::JointStereo, 35, 83, 229),
        (SamplingFrequency::Hz48000, ChannelMode::JointStereo, 33, 79, 237),
        (SamplingFrequency::Hz44100, ChannelMode::Mono, 31, 70, 193),
        (SamplingFrequency::Hz48000, ChannelMode::Mono, 29, 66, 198),
        (SamplingFrequency::Hz44100, ChannelMode::JointStereo, 53, 119, 328),
        (SamplingFrequency::Hz48000, ChannelMode::JointStereo, 51, 115, 345),
    ];
    for (frequency, mode, bitpool, len, kbps) in rows {
        let c = Config { frequency, ..config(mode, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Loudness, bitpool) };
        assert_eq!(c.frame_len(), len, "{c:?}");
        // The table rounds to the nearest kb/s.
        assert_eq!((c.bit_rate_for(bitpool) + 500) / 1000, kbps, "{c:?}");
    }
}

#[test]
fn bitpool_policies() {
    let c = config(ChannelMode::JointStereo, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Loudness, 2);
    // What `bt` asks for: Table 4.7's middle quality.
    assert_eq!(BitpoolPolicy::TargetBitrate(229_000).choose(c, 2, 53), Ok(35));
    assert_eq!(BitpoolPolicy::TargetBitrate(328_000).choose(c, 2, 53), Ok(53));
    assert_eq!(BitpoolPolicy::TargetBitrate(1).choose(c, 10, 53), Ok(10));
    assert_eq!(BitpoolPolicy::MaxPacketBytes(83).choose(c, 2, 53), Ok(35));
    assert_eq!(BitpoolPolicy::Fixed(40).choose(c, 2, 35), Err(Error::UnsupportedConfiguration));
    assert_eq!(BitpoolPolicy::Fixed(2).choose(c, 3, 2), Err(Error::InvalidParameter));
}

#[test]
fn capabilities_wire_and_negotiation() {
    // A sink offering everything, bitpool 2..53 (the common headphone answer).
    let wire = [0x00, 0x00, 0xFF, 0xFF, 2, 53];
    let sink = Capabilities::decode(&wire).unwrap();
    let mut out = [0u8; CAPABILITY_LEN];
    assert_eq!(sink.encode(&mut out), Ok(CAPABILITY_LEN));
    assert_eq!(out, wire);
    let common = Capabilities::a2dp_mandatory().intersect(&sink).unwrap();
    let prefs = Preferences { bitpool: BitpoolPolicy::TargetBitrate(229_000), ..Preferences::default() };
    let chosen = common.select(&prefs).unwrap();
    assert_eq!(chosen, config(ChannelMode::JointStereo, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Loudness, 35));
    let set = Capabilities::from_config(chosen);
    set.encode(&mut out).unwrap();
    assert_eq!(out, [0x00, 0x00, 0x21, 0x15, 35, 35]);

    // A sink with only 48 kHz stereo SNR and a large range: fallbacks, capped bitpool.
    let odd = Capabilities::decode(&[0x00, 0x00, 0x12, 0x16, 2, 250]).unwrap();
    let c = odd.select(&Preferences::default()).unwrap();
    assert_eq!((c.frequency, c.channel_mode, c.allocation, c.bitpool), (SamplingFrequency::Hz48000, ChannelMode::Stereo, AllocationMethod::Snr, 48));

    assert_eq!(Capabilities::decode(&[0x00, 0x00, 0x00, 0xFF, 2, 53]), Err(Error::InvalidParameter));
    assert_eq!(Capabilities::decode(&[0x10, 0x00, 0xFF, 0xFF, 2, 53]), Err(Error::InvalidParameter));
    assert_eq!(Capabilities::decode(&[0x00, 0x00, 0xFF, 0xFF, 2]), Err(Error::Truncated));
    let mono_only = Capabilities { channel_modes: 0x08, ..Capabilities::a2dp_mandatory() };
    let stereo_only = Capabilities { channel_modes: 0x02, ..Capabilities::a2dp_mandatory() };
    assert_eq!(mono_only.intersect(&stereo_only), Err(Error::NoCommonConfiguration));
}

/// A two-tone test signal, different in each channel so joint stereo has work to do.
fn signal(frames: usize, channels: usize, rate: f64) -> Vec<i16> {
    let mut pcm = Vec::with_capacity(frames * channels);
    for n in 0..frames {
        let t = n as f64 / rate;
        for ch in 0..channels {
            let f = if ch == 0 { 440.0 } else { 1_000.0 };
            let v = 0.5 * (2.0 * core::f64::consts::PI * f * t).sin() + 0.2 * (2.0 * core::f64::consts::PI * 5_000.0 * t).sin();
            pcm.push((v * 32_000.0) as i16);
        }
    }
    pcm
}

/// Encode then decode, returning the decoded PCM.
fn roundtrip(c: Config, pcm: &[i16]) -> Vec<i16> {
    let mut enc = Encoder::new(c).unwrap();
    let mut dec = Decoder::new();
    let mut frame = [0u8; MAX_FRAME_LEN];
    let mut out = [0i16; MAX_PCM_SAMPLES];
    let mut decoded = Vec::new();
    for chunk in pcm.chunks_exact(c.pcm_samples()) {
        let len = enc.encode(chunk, &mut frame).unwrap();
        assert_eq!(len, c.frame_len());
        let info = dec.decode(&frame[..len], &mut out).unwrap();
        assert_eq!((info.config, info.bytes_consumed, info.samples), (c, len, c.pcm_samples()));
        decoded.extend_from_slice(&out[..info.samples]);
    }
    decoded
}

/// SNR in dB of `got` against `want` delayed by the codec, at the delay that fits best.
fn snr(want: &[i16], got: &[i16], channels: usize) -> f64 {
    snr_at(want, got, channels, None).0
}

/// [`snr`] at a known delay in sample frames, or at the best one; returns the delay used.
fn snr_at(want: &[i16], got: &[i16], channels: usize, known: Option<usize>) -> (f64, usize) {
    let skip = 1024 * channels; // past the filters' start-up
    let measure = |delay: usize, end: usize| {
        let d = delay * channels;
        let (mut signal, mut noise) = (0.0f64, 0.0f64);
        for i in skip..end.min(got.len()).min(want.len() + d) {
            let w = f64::from(want[i - d]);
            let e = f64::from(got[i]) - w;
            signal += w * w;
            noise += e * e;
        }
        10.0 * (signal / noise.max(1.0)).log10()
    };
    // The codec's delay, found on a short window, then the SNR over everything.
    let window = skip + 1024 * channels;
    let delay = known.unwrap_or_else(|| (0..400).map(|d| (measure(d, window), d)).max_by(|a, b| a.0.total_cmp(&b.0)).unwrap().1);
    (measure(delay, usize::MAX), delay)
}

#[test]
fn roundtrip_every_mode() {
    let mut delays = [None; 2];
    for mode in ChannelMode::ALL {
        for subbands in Subbands::ALL {
            for blocks in Blocks::ALL {
                for allocation in AllocationMethod::ALL {
                    let limit = Config::bitpool_limit(mode, subbands).min(MAX_BITPOOL as usize) as u8;
                    // Highest first: the delay cached for the subband count comes from a clean run.
                    for bitpool in [limit, limit / 2, MIN_BITPOOL] {
                        let c = config(mode, subbands, blocks, allocation, bitpool);
                        let pcm = signal(c.pcm_frames() * (8192 / c.pcm_frames()), c.channels(), 44_100.0);
                        let got = roundtrip(c, &pcm);
                        // The delay is the filterbanks', a function of the subband count alone.
                        let (db, d) = snr_at(&pcm, &got, c.channels(), delays[subbands.raw() as usize]);
                        delays[subbands.raw() as usize] = Some(d);
                        // Bitpool 2 is a few bits per frame and only has to decode; the high end
                        // must sound like the input.
                        let floor = if bitpool == limit && limit >= 32 { 30.0 } else { -10.0 };
                        assert!(db > floor, "{c:?}: SNR {db:.1} dB");
                    }
                }
            }
        }
    }
}

#[test]
fn bt_setting_is_transparent() {
    let c = config(ChannelMode::JointStereo, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Loudness, 35);
    let pcm = signal(44_100, 2, 44_100.0);
    let db = snr(&pcm, &roundtrip(c, &pcm), 2);
    assert!(db > 35.0, "SNR {db:.1} dB");
}

#[test]
fn decoder_rejects_damage() {
    let c = config(ChannelMode::Stereo, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Loudness, 32);
    let mut enc = Encoder::new(c).unwrap();
    let mut frame = [0u8; MAX_FRAME_LEN];
    let len = enc.encode(&signal(c.pcm_frames(), 2, 44_100.0), &mut frame).unwrap();
    let mut out = [0i16; MAX_PCM_SAMPLES];
    let mut dec = Decoder::new();
    let mut bad = frame;
    bad[5] ^= 0x10; // a scale factor
    assert_eq!(dec.decode(&bad[..len], &mut out), Err(Error::BadCrc));
    bad = frame;
    bad[0] = 0x9D;
    assert_eq!(dec.decode(&bad[..len], &mut out), Err(Error::BadSyncWord));
    assert_eq!(dec.decode(&frame[..len - 1], &mut out), Err(Error::Truncated));
    assert_eq!(dec.decode(&frame[..len], &mut out[..10]), Err(Error::BufferTooSmall));
    // The worst a peer can send: scale factor 15 everywhere, every sample at full scale.
    let worst = config(ChannelMode::JointStereo, Subbands::Eight, Blocks::Sixteen, AllocationMethod::Snr, 250);
    let mut frame = std::vec![0xFFu8; worst.frame_len()];
    frame[0] = SBC_SYNC_WORD;
    frame[1] = worst.header_octet();
    frame[2] = 250;
    let end = 32 + 8 + 2 * 8 * 4;
    frame[3] = crate::frame::crc(&frame, end);
    let mut big = [0i16; MAX_PCM_SAMPLES];
    for _ in 0..4 {
        dec.decode(&frame, &mut big).unwrap();
    }
    assert_eq!(Encoder::new(worst).err(), Some(Error::InvalidParameter));
    assert_eq!(enc.encode(&[0; 3], &mut [0; MAX_FRAME_LEN]), Err(Error::InvalidSampleCount));
}

fn conformance_dir() -> Option<std::path::PathBuf> {
    std::env::var_os("SBC_CONFORMANCE_DIR").map(Into::into)
}

/// Every frame of every SIG reference bitstream decodes: sync, header, CRC, frame length.
#[test]
fn sig_bitstreams_decode() {
    let Some(dir) = conformance_dir() else { return };
    let mut files = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "sbc") {
            continue;
        }
        let data = std::fs::read(&path).unwrap();
        let mut dec = Decoder::new();
        let mut out = [0i16; 2 * 16 * 8];
        let (mut at, mut frames) = (0, 0);
        while at < data.len() {
            let info = dec.decode(&data[at..], &mut out).unwrap_or_else(|e| panic!("{path:?} frame {frames} at {at}: {e}"));
            at += info.bytes_consumed;
            frames += 1;
        }
        assert!(frames > 0);
        files += 1;
    }
    assert!(files > 0, "no .sbc files in {dir:?}");
}

/// The PCM of a 16-bit PCM WAV file and its channel count and rate.
fn read_wav(path: &std::path::Path) -> (Vec<i16>, usize, u32) {
    let data = std::fs::read(path).unwrap();
    let (mut at, mut channels, mut rate) = (12, 0, 0);
    while at + 8 <= data.len() {
        let id = &data[at..at + 4];
        let len = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &data[at + 8..(at + 8 + len).min(data.len())];
        if id == b"fmt " {
            channels = usize::from(u16::from_le_bytes([body[2], body[3]]));
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
        } else if id == b"data" {
            let pcm = body.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
            return (pcm, channels, rate);
        }
        at += 8 + len + (len & 1);
    }
    panic!("{path:?}: no data chunk");
}

/// Our encoder against the SIG reference encoder: for every reference bitstream whose input WAV
/// is found (same channel count and rate, the decoded reference most like the WAV), encode the WAV
/// with the reference's configuration and compare frame by frame. Prints the agreement; fails
/// when our frames decode clearly worse than the reference's.
#[test]
fn sig_encoder_agreement() {
    let Some(dir) = conformance_dir() else { return };
    let mut wavs = Vec::new();
    let mut streams = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        match path.extension().and_then(|e| e.to_str()) {
            Some("wav") => wavs.push((path.clone(), read_wav(&path))),
            Some("sbc") => streams.push(path),
            _ => {}
        }
    }
    streams.sort();
    for path in streams {
        let data = std::fs::read(&path).unwrap();
        let first = Decoder::parse_config(&data).unwrap();
        if first.validate().is_err() {
            std::println!("{}: bitpool {} beyond what we encode, skipped", path.display(), first.bitpool);
            continue;
        }
        let rate = first.frequency.hertz();
        let mut reference = Vec::new();
        let mut dec = Decoder::new();
        let mut out = [0i16; MAX_PCM_SAMPLES];
        let mut frames = Vec::new();
        let mut at = 0;
        let mut uniform = true;
        while at < data.len() {
            let info = dec.decode(&data[at..], &mut out).unwrap();
            uniform &= info.config == first;
            frames.push(&data[at..at + info.bytes_consumed]);
            reference.extend_from_slice(&out[..info.samples]);
            at += info.bytes_consumed;
        }
        if !uniform {
            std::println!("{}: configuration changes mid-stream, skipped", path.display());
            continue;
        }
        let channels = first.channels();
        let candidates = wavs.iter().filter(|(_, (_, c, r))| *c == channels && *r == rate);
        let Some((wav, (pcm, _, _), ref_db)) = candidates
            .map(|(p, w)| (p, w, snr(&w.0[..w.0.len().min(reference.len())], &reference, channels)))
            .max_by(|a, b| a.2.total_cmp(&b.2))
        else {
            std::println!("{}: no input WAV with {channels} channel(s) at {rate} Hz", path.display());
            continue;
        };
        let mut enc = Encoder::new(first).unwrap();
        let mut ours = Vec::new();
        let mut buf = [0u8; MAX_FRAME_LEN];
        let mut same = 0;
        let mut dec = Decoder::new();
        for (i, chunk) in pcm.chunks_exact(first.pcm_samples()).enumerate() {
            let len = enc.encode(chunk, &mut buf).unwrap();
            if frames.get(i).is_some_and(|f| *f == &buf[..len]) {
                same += 1;
            }
            let info = dec.decode(&buf[..len], &mut out).unwrap();
            ours.extend_from_slice(&out[..info.samples]);
        }
        let our_db = snr(&pcm[..pcm.len().min(ours.len())], &ours, channels);
        std::println!(
            "{}: {:?} vs {}: {same}/{} frames identical, SNR reference {ref_db:.1} dB, ours {our_db:.1} dB",
            path.file_name().unwrap().to_string_lossy(),
            first,
            wav.file_name().unwrap().to_string_lossy(),
            frames.len(),
        );
        if ref_db > 10.0 {
            assert!(our_db > ref_db - 3.0, "{path:?}: ours {our_db:.1} dB, reference {ref_db:.1} dB");
        }
    }
}
