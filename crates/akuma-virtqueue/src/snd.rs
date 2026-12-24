//! The virtio-snd wire format (virtio 1.2 §5.14), shared by the driver
//! (`akuma-virtio::sound`) and the device model (`akuma-virtio-mic`), so the two
//! cannot disagree about a layout.
//!
//! Everything is little-endian and packed exactly as the specification draws
//! it; each message is a fixed-size byte array built or read here, so neither
//! side casts a pointer to a struct.
//!
//! Queues: [`Q_CONTROL`] (requests and their responses), [`Q_EVENT`] (device
//! notifications), [`Q_TX`] (playback: header, PCM, status) and [`Q_RX`]
//! (capture: header, then device-writable PCM and status).

/// The control queue.
pub const Q_CONTROL: u16 = 0;
/// The event queue.
pub const Q_EVENT: u16 = 1;
/// The playback data queue.
pub const Q_TX: u16 = 2;
/// The capture data queue.
pub const Q_RX: u16 = 3;
/// Number of queues a virtio-snd device has.
pub const QUEUES: usize = 4;

/// Configuration space (`virtio_snd_config`): number of jacks.
pub const CFG_JACKS: usize = 0;
/// Configuration space: number of PCM streams.
pub const CFG_STREAMS: usize = 4;
/// Configuration space: number of channel maps.
pub const CFG_CHMAPS: usize = 8;

/// Request and response codes (`VIRTIO_SND_R_*`, `VIRTIO_SND_S_*`).
pub mod code {
    /// Query jack information.
    pub const JACK_INFO: u32 = 1;
    /// Remap a jack.
    pub const JACK_REMAP: u32 = 2;
    /// Query PCM stream information.
    pub const PCM_INFO: u32 = 0x0100;
    /// Set a stream's parameters.
    pub const PCM_SET_PARAMS: u32 = 0x0101;
    /// Prepare a stream.
    pub const PCM_PREPARE: u32 = 0x0102;
    /// Release a stream.
    pub const PCM_RELEASE: u32 = 0x0103;
    /// Start a stream.
    pub const PCM_START: u32 = 0x0104;
    /// Stop a stream.
    pub const PCM_STOP: u32 = 0x0105;
    /// Query channel maps.
    pub const CHMAP_INFO: u32 = 0x0200;
    /// Event: a period elapsed.
    pub const EVT_PCM_PERIOD_ELAPSED: u32 = 0x1100;
    /// Event: an underrun (playback) or overrun (capture).
    pub const EVT_PCM_XRUN: u32 = 0x1101;
    /// Success.
    pub const S_OK: u32 = 0x8000;
    /// Malformed request, or not valid in the stream's state.
    pub const S_BAD_MSG: u32 = 0x8001;
    /// Not supported.
    pub const S_NOT_SUPP: u32 = 0x8002;
    /// I/O error.
    pub const S_IO_ERR: u32 = 0x8003;
}

/// Data direction of a stream (`VIRTIO_SND_D_*`).
pub const D_OUTPUT: u8 = 0;
/// See [`D_OUTPUT`].
pub const D_INPUT: u8 = 1;

/// Sample formats (`VIRTIO_SND_PCM_FMT_*`): the value is the bit position in
/// [`PcmInfo::formats`].
pub mod fmt {
    /// Unsigned 8-bit.
    pub const U8: u8 = 4;
    /// Signed 16-bit.
    pub const S16: u8 = 5;
    /// Signed 32-bit.
    pub const S32: u8 = 17;
    /// 32-bit IEEE float.
    pub const FLOAT: u8 = 19;
}

/// Bytes per sample of a format this crate knows, `None` for the others.
#[must_use]
pub const fn sample_bytes(format: u8) -> Option<u32> {
    match format {
        fmt::U8 => Some(1),
        fmt::S16 => Some(2),
        fmt::S32 | fmt::FLOAT => Some(4),
        _ => None,
    }
}

/// Frame rates (`VIRTIO_SND_PCM_RATE_*`), indexed by their code: the code is
/// the bit position in [`PcmInfo::rates`].
pub const RATES: [u32; 14] = [
    5512, 8000, 11025, 16000, 22050, 32000, 44100, 48000, 64000, 88200, 96000, 176400, 192000, 384000,
];

/// The rate code for `hz`, if the specification has one.
#[must_use]
pub fn rate_code(hz: u32) -> Option<u8> {
    RATES.iter().position(|&r| r == hz).and_then(|i| u8::try_from(i).ok())
}

/// The rate in Hz of a rate code.
#[must_use]
pub fn rate_hz(code: u8) -> Option<u32> {
    RATES.get(usize::from(code)).copied()
}

/// `virtio_snd_hdr`: a bare code.
pub const HDR_LEN: usize = 4;
/// `virtio_snd_query_info`.
pub const QUERY_INFO_LEN: usize = 16;
/// `virtio_snd_pcm_info`.
pub const PCM_INFO_LEN: usize = 32;
/// `virtio_snd_pcm_hdr`: code and stream id.
pub const PCM_HDR_LEN: usize = 8;
/// `virtio_snd_pcm_set_params`.
pub const SET_PARAMS_LEN: usize = 24;
/// `virtio_snd_pcm_xfer`: the stream id that heads a data message.
pub const XFER_LEN: usize = 4;
/// `virtio_snd_pcm_status`: status and latency in bytes, ending a data message.
pub const PCM_STATUS_LEN: usize = 8;
/// `virtio_snd_event`.
pub const EVENT_LEN: usize = 8;

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn le64(b: &[u8], at: usize) -> u64 {
    u64::from(le32(b, at)) | (u64::from(le32(b, at + 4)) << 32)
}

/// The code at the start of any message (a request's type, a response's status).
#[must_use]
pub fn code_of(b: &[u8]) -> Option<u32> {
    (b.len() >= HDR_LEN).then(|| le32(b, 0))
}

/// `virtio_snd_query_info`: ask for `count` items of `size` bytes from `start`.
#[must_use]
pub fn query_info(code: u32, start: u32, count: u32, size: u32) -> [u8; QUERY_INFO_LEN] {
    let mut b = [0; QUERY_INFO_LEN];
    b[0..4].copy_from_slice(&code.to_le_bytes());
    b[4..8].copy_from_slice(&start.to_le_bytes());
    b[8..12].copy_from_slice(&count.to_le_bytes());
    b[12..16].copy_from_slice(&size.to_le_bytes());
    b
}

/// A decoded `virtio_snd_query_info`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryInfo {
    /// Which `*_INFO` request.
    pub code: u32,
    /// First item.
    pub start: u32,
    /// Number of items.
    pub count: u32,
    /// Bytes the driver allotted per item.
    pub size: u32,
}

impl QueryInfo {
    /// Decode the first [`QUERY_INFO_LEN`] bytes of `b`.
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= QUERY_INFO_LEN)
            .then(|| Self { code: le32(b, 0), start: le32(b, 4), count: le32(b, 8), size: le32(b, 12) })
    }
}

/// `virtio_snd_pcm_info`: what one stream can do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PcmInfo {
    /// `virtio_snd_info.hda_fn_nid`.
    pub hda_fn_nid: u32,
    /// `1 << VIRTIO_SND_PCM_F_*` the stream supports.
    pub features: u32,
    /// `1 << VIRTIO_SND_PCM_FMT_*`.
    pub formats: u64,
    /// `1 << VIRTIO_SND_PCM_RATE_*`.
    pub rates: u64,
    /// [`D_OUTPUT`] or [`D_INPUT`].
    pub direction: u8,
    /// Fewest channels.
    pub channels_min: u8,
    /// Most channels.
    pub channels_max: u8,
}

impl PcmInfo {
    /// The wire form.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; PCM_INFO_LEN] {
        let mut b = [0; PCM_INFO_LEN];
        b[0..4].copy_from_slice(&self.hda_fn_nid.to_le_bytes());
        b[4..8].copy_from_slice(&self.features.to_le_bytes());
        b[8..16].copy_from_slice(&self.formats.to_le_bytes());
        b[16..24].copy_from_slice(&self.rates.to_le_bytes());
        b[24] = self.direction;
        b[25] = self.channels_min;
        b[26] = self.channels_max;
        b
    }

    /// Decode the first [`PCM_INFO_LEN`] bytes of `b`.
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= PCM_INFO_LEN).then(|| Self {
            hda_fn_nid: le32(b, 0),
            features: le32(b, 4),
            formats: le64(b, 8),
            rates: le64(b, 16),
            direction: b[24],
            channels_min: b[25],
            channels_max: b[26],
        })
    }

    /// Does the stream take `format`?
    #[must_use]
    pub const fn has_format(&self, format: u8) -> bool {
        format < 64 && self.formats & (1 << format) != 0
    }

    /// Does the stream take rate code `rate`?
    #[must_use]
    pub const fn has_rate(&self, rate: u8) -> bool {
        rate < 64 && self.rates & (1 << rate) != 0
    }
}

/// `virtio_snd_pcm_hdr`: a stream request with no body (`PREPARE`, `START`,
/// `STOP`, `RELEASE`).
#[must_use]
pub fn pcm_hdr(code: u32, stream: u32) -> [u8; PCM_HDR_LEN] {
    let mut b = [0; PCM_HDR_LEN];
    b[0..4].copy_from_slice(&code.to_le_bytes());
    b[4..8].copy_from_slice(&stream.to_le_bytes());
    b
}

/// The stream id of a `virtio_snd_pcm_hdr` (bytes 4..8).
#[must_use]
pub fn pcm_hdr_stream(b: &[u8]) -> Option<u32> {
    (b.len() >= PCM_HDR_LEN).then(|| le32(b, 4))
}

/// `virtio_snd_pcm_set_params`, decoded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Params {
    /// Stream id.
    pub stream: u32,
    /// Size of the whole buffer, in bytes.
    pub buffer_bytes: u32,
    /// Size of one period, in bytes.
    pub period_bytes: u32,
    /// `1 << VIRTIO_SND_PCM_F_*` the driver selected.
    pub features: u32,
    /// Channels.
    pub channels: u8,
    /// A [`fmt`] code.
    pub format: u8,
    /// A rate code (index into [`RATES`]).
    pub rate: u8,
}

impl Params {
    /// The wire form, code included.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; SET_PARAMS_LEN] {
        let mut b = [0; SET_PARAMS_LEN];
        b[0..8].copy_from_slice(&pcm_hdr(code::PCM_SET_PARAMS, self.stream));
        b[8..12].copy_from_slice(&self.buffer_bytes.to_le_bytes());
        b[12..16].copy_from_slice(&self.period_bytes.to_le_bytes());
        b[16..20].copy_from_slice(&self.features.to_le_bytes());
        b[20] = self.channels;
        b[21] = self.format;
        b[22] = self.rate;
        b
    }

    /// Decode a `SET_PARAMS` request (the code is not checked).
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        (b.len() >= SET_PARAMS_LEN).then(|| Self {
            stream: le32(b, 4),
            buffer_bytes: le32(b, 8),
            period_bytes: le32(b, 12),
            features: le32(b, 16),
            channels: b[20],
            format: b[21],
            rate: b[22],
        })
    }

    /// Bytes in one frame, if the format is one this crate knows.
    #[must_use]
    pub fn frame_bytes(&self) -> Option<u32> {
        sample_bytes(self.format).map(|s| s * u32::from(self.channels))
    }
}

/// `virtio_snd_pcm_xfer`: the header of a data message.
#[must_use]
pub const fn xfer(stream: u32) -> [u8; XFER_LEN] {
    stream.to_le_bytes()
}

/// `virtio_snd_pcm_status`: what the device writes at the end of a data message.
#[must_use]
pub fn pcm_status(status: u32, latency_bytes: u32) -> [u8; PCM_STATUS_LEN] {
    let mut b = [0; PCM_STATUS_LEN];
    b[0..4].copy_from_slice(&status.to_le_bytes());
    b[4..8].copy_from_slice(&latency_bytes.to_le_bytes());
    b
}

/// What the driver wants from a stream; [`choose`] matches it to a [`PcmInfo`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Want {
    /// Preferred rate in Hz.
    pub rate: u32,
    /// Preferred channel count.
    pub channels: u8,
}

/// The parameters to set: format, rate and channels a stream supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// A [`fmt`] code.
    pub format: u8,
    /// A rate code.
    pub rate: u8,
    /// Channels.
    pub channels: u8,
}

impl Choice {
    /// The rate in Hz.
    #[must_use]
    pub fn hz(&self) -> u32 {
        rate_hz(self.rate).unwrap_or(0)
    }
}

/// Pick parameters for a stream.
///
/// S16 is required (it is what the kernel converts from); the wanted rate if
/// offered, else the offered rate nearest to it; the wanted channel count
/// clamped into the stream's range.
#[must_use]
pub fn choose(info: &PcmInfo, want: Want) -> Option<Choice> {
    if !info.has_format(fmt::S16) || info.channels_min == 0 || info.channels_min > info.channels_max {
        return None;
    }
    let mut best: Option<(u8, u32)> = None;
    for (code, &hz) in RATES.iter().enumerate() {
        let Ok(code) = u8::try_from(code) else { continue };
        if !info.has_rate(code) {
            continue;
        }
        let dist = hz.abs_diff(want.rate);
        if best.is_none_or(|(_, d)| dist < d) {
            best = Some((code, dist));
        }
    }
    let (rate, _) = best?;
    let channels = want.channels.clamp(info.channels_min, info.channels_max);
    Some(Choice { format: fmt::S16, rate, channels })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts_are_the_specifications_sizes() {
        assert_eq!(PcmInfo::default().to_bytes().len(), 32);
        assert_eq!(Params::default().to_bytes().len(), 24);
        assert_eq!(query_info(code::PCM_INFO, 0, 1, 32).len(), 16);
    }

    #[test]
    fn pcm_info_round_trips_and_places_each_field() {
        let i = PcmInfo {
            hda_fn_nid: 7,
            features: 0,
            formats: 1 << fmt::S16 | 1 << fmt::FLOAT,
            rates: 1 << 7,
            direction: D_INPUT,
            channels_min: 1,
            channels_max: 2,
        };
        let b = i.to_bytes();
        assert_eq!(b[8], 1 << 5); // S16 is bit 5
        assert_eq!(b[10], 1 << 3); // FLOAT is bit 19
        assert_eq!(b[16], 0x80); // 48 kHz is code 7
        assert_eq!((b[24], b[25], b[26]), (1, 1, 2));
        assert_eq!(PcmInfo::parse(&b), Some(i));
    }

    #[test]
    fn set_params_puts_the_byte_fields_after_three_words() {
        let p = Params { stream: 3, buffer_bytes: 8192, period_bytes: 2048, features: 0, channels: 2, format: fmt::S16, rate: 7 };
        let b = p.to_bytes();
        assert_eq!(code_of(&b), Some(code::PCM_SET_PARAMS));
        assert_eq!(pcm_hdr_stream(&b), Some(3));
        assert_eq!(&b[20..24], &[2, 5, 7, 0]);
        assert_eq!(Params::parse(&b), Some(p));
        assert_eq!(p.frame_bytes(), Some(4));
    }

    #[test]
    fn rate_codes_are_positions_in_the_table() {
        assert_eq!(rate_code(48000), Some(7));
        assert_eq!(rate_code(44100), Some(6));
        assert_eq!(rate_code(12345), None);
        assert_eq!(rate_hz(1), Some(8000));
        assert_eq!(rate_hz(14), None);
    }

    #[test]
    fn choose_takes_the_exact_rate_else_the_nearest() {
        let mut i = PcmInfo { formats: 1 << fmt::S16, rates: 1 << 6 | 1 << 7, channels_min: 1, channels_max: 2, ..PcmInfo::default() };
        let c = choose(&i, Want { rate: 48000, channels: 2 }).unwrap();
        assert_eq!((c.rate, c.channels, c.hz()), (7, 2, 48000));
        i.rates = 1 << 3 | 1 << 6; // 16 kHz, 44.1 kHz
        assert_eq!(choose(&i, Want { rate: 48000, channels: 4 }).unwrap().hz(), 44100);
        assert_eq!(choose(&i, Want { rate: 48000, channels: 4 }).unwrap().channels, 2);
        assert_eq!(choose(&i, Want { rate: 8000, channels: 0 }).unwrap(), Choice { format: fmt::S16, rate: 3, channels: 1 });
    }

    #[test]
    fn choose_refuses_a_stream_without_s16_or_rates() {
        let i = PcmInfo { formats: 1 << fmt::FLOAT, rates: 1 << 7, channels_min: 1, channels_max: 2, ..PcmInfo::default() };
        assert_eq!(choose(&i, Want { rate: 48000, channels: 2 }), None);
        let i = PcmInfo { formats: 1 << fmt::S16, rates: 0, channels_min: 1, channels_max: 2, ..PcmInfo::default() };
        assert_eq!(choose(&i, Want { rate: 48000, channels: 2 }), None);
        let i = PcmInfo { formats: 1 << fmt::S16, rates: 1 << 7, channels_min: 3, channels_max: 2, ..PcmInfo::default() };
        assert_eq!(choose(&i, Want { rate: 48000, channels: 2 }), None);
    }
}
