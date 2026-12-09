// SPDX-License-Identifier: GPL-3.0-or-later
//! Audio encoders of the recorder: AAC (Media Foundation, or FFmpeg's own), Opus, FLAC, PCM. Input is 48 kHz 32-bit
//! float in 2, 6 (5.1) or 8 (7.1) channels; swresample converts to whatever the encoder wants, and a FIFO cuts the
//! frame size it asks for.

use ffmpeg_next::format::Sample;
use ffmpeg_next::format::sample::Type as SampleType;
use ffmpeg_next::software::resampling;
use ffmpeg_next::{ChannelLayout, Dictionary, Packet, Rational, codec, encoder, frame};

use crate::recorder::{OutputContainer, RecordError};
use crate::registry::Family;

/// The sample rate of the recorder's audio input.
pub const SAMPLE_RATE: u32 = 48_000;

/// FFmpeg's layout for a track of `channels` interleaved channels (the order Windows delivers).
pub fn layout_of(channels: usize) -> ChannelLayout {
    match channels {
        1 => ChannelLayout::MONO,
        6 => ChannelLayout::_5POINT1_BACK,
        8 => ChannelLayout::_7POINT1,
        _ => ChannelLayout::STEREO,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Aac,
    Opus,
    Flac,
    Pcm16,
    Pcm24,
}

impl AudioCodec {
    /// `auto` = Opus in MKV and WebM, else AAC (Windows Media Player and editors fail on Opus in MP4).
    pub fn from_setting(name: &str, container: OutputContainer, video: Family) -> Option<Self> {
        Some(match name {
            "auto" => Self::auto(container, video),
            "aac" => Self::Aac,
            "opus" => Self::Opus,
            "flac" => Self::Flac,
            "pcm" | "pcm16" => Self::Pcm16,
            "pcm24" => Self::Pcm24,
            _ => return None,
        })
    }

    /// What `auto` stands for.
    pub const fn auto(container: OutputContainer, _video: Family) -> Self {
        if matches!(container, OutputContainer::WebM | OutputContainer::Mkv) { Self::Opus } else { Self::Aac }
    }

    /// FFmpeg encoder names to try, best first, for `kbps` kbit/s.
    pub(crate) fn encoder_names(self, kbps: usize) -> &'static [&'static str] {
        match self {
            // Media Foundation's AAC encoder only knows 96 to 192 kbit/s and quietly gives 192 above: FFmpeg's own
            // encoder takes the higher rates.
            Self::Aac if kbps > 192 => &["aac"],
            Self::Aac => &["aac_mf", "aac"],
            Self::Opus => &["libopus"],
            Self::Flac => &["flac"],
            Self::Pcm16 => &["pcm_s16le"],
            Self::Pcm24 => &["pcm_s24le"],
        }
    }
}

#[derive(Debug, Clone)]
pub struct AudioTrackConfig {
    /// Track name in the file (the sources it holds).
    pub title: String,
    pub codec: AudioCodec,
    pub bitrate_kbps: u32,
    /// Variable bit rate where the encoder offers it (Opus); AAC stays constant.
    pub vbr: bool,
    /// Channels of the samples fed to the track: 2, 6 or 8.
    pub channels: usize,
}

impl AudioCodec {
    /// Whether the codec can carry more than two channels in `container`. AAC (Media Foundation) and the WebM/MP4
    /// players in the wild cannot be counted on, so those stay stereo.
    pub fn surround_in(self, container: OutputContainer) -> bool {
        container == OutputContainer::Mkv && matches!(self, Self::Opus | Self::Flac | Self::Pcm16 | Self::Pcm24)
    }
}

/// One track's encoder, fed with interleaved f32 samples.
pub(crate) struct AudioEncoder {
    pub(crate) encoder: encoder::Audio,
    pub(crate) codec: ffmpeg_next::Codec,
    resampler: resampling::Context,
    fifo: Vec<f32>,
    input: frame::Audio,
    converted: frame::Audio,
    frame_samples: usize,
    channels: usize,
    /// Index (in samples) of the next frame to encode.
    next_pts: i64,
}

impl AudioEncoder {
    pub(crate) fn open(cfg: &AudioTrackConfig, global_header: bool) -> Result<Self, RecordError> {
        let channels = if matches!(cfg.channels, 1 | 2 | 6 | 8) { cfg.channels } else { 2 };
        // The setting is for a stereo pair: surround gets its share per extra pair.
        let kbps = cfg.bitrate_kbps as usize * channels.max(2) / 2;
        // The first encoder this FFmpeg has that opens: Media Foundation's AAC is missing from Windows N without its
        // Media Feature Pack, though FFmpeg knows its name.
        let mut failure = None;
        let mut found = None;
        for name in cfg.codec.encoder_names(kbps) {
            let Some(codec) = encoder::find_by_name(name) else {
                continue;
            };
            match Self::open_codec(codec, cfg, channels, kbps, global_header) {
                Ok(opened) => {
                    found = Some(opened);
                    break;
                }
                Err(e) => failure = Some(e),
            }
        }
        let (codec, opened, format, layout) = match (found, failure) {
            (Some(found), _) => found,
            (None, Some(e)) => return Err(e),
            (None, None) => {
                return Err(RecordError::Config(format!("no encoder for {:?} in this FFmpeg", cfg.codec)));
            }
        };
        let resampler = resampling::Context::get(
            Sample::F32(SampleType::Packed),
            layout,
            SAMPLE_RATE,
            format,
            layout,
            SAMPLE_RATE,
        )?;
        let frame_samples = match opened.frame_size() as usize {
            0 => 960,
            n => n,
        };
        let mut input = frame::Audio::new(Sample::F32(SampleType::Packed), frame_samples, layout);
        input.set_rate(SAMPLE_RATE);
        Ok(Self {
            encoder: opened,
            codec,
            resampler,
            fifo: Vec::new(),
            input,
            converted: frame::Audio::empty(),
            frame_samples,
            channels,
            next_pts: 0,
        })
    }

    /// `codec` opened for `cfg`, with the sample format and the layout it takes.
    fn open_codec(
        codec: ffmpeg_next::Codec,
        cfg: &AudioTrackConfig,
        channels: usize,
        kbps: usize,
        global_header: bool,
    ) -> Result<(ffmpeg_next::Codec, encoder::Audio, Sample, ChannelLayout), RecordError> {
        let mut ctx = codec::context::Context::new_with_codec(codec).encoder().audio()?;
        let format = codec
            .audio()
            .ok()
            .and_then(|a| a.formats())
            .and_then(|mut f| f.next())
            .ok_or_else(|| RecordError::Config("audio encoder without sample formats".into()))?;
        ctx.set_rate(SAMPLE_RATE as i32);
        let layout = layout_of(channels);
        ctx.set_channel_layout(layout);
        ctx.set_format(format);
        ctx.set_time_base(Rational(1, SAMPLE_RATE as i32));
        if !matches!(cfg.codec, AudioCodec::Flac | AudioCodec::Pcm16 | AudioCodec::Pcm24) {
            ctx.set_bit_rate(kbps * 1000);
        }
        if global_header {
            ctx.set_flags(codec::Flags::GLOBAL_HEADER);
        }
        let mut options = Dictionary::new();
        match cfg.codec {
            AudioCodec::Opus => options.set("vbr", if cfg.vbr { "on" } else { "off" }),
            AudioCodec::Flac => options.set("compression_level", "5"),
            _ => {}
        }
        let opened = ctx.open_with(options)?;
        Ok((codec, opened, format, layout))
    }

    pub(crate) fn channels(&self) -> usize {
        self.channels
    }

    /// Queues samples and returns the packets that became ready.
    pub(crate) fn push(&mut self, mut samples: &[f32]) -> Result<Vec<Packet>, RecordError> {
        let mut packets = Vec::new();
        let per_frame = self.frame_samples * self.channels;
        // Only the incomplete tail needs storage. Whole frames can be borrowed from the caller, without a new
        // allocation and without shifting all the later samples for every encoded frame.
        if !self.fifo.is_empty() {
            let take = (per_frame - self.fifo.len()).min(samples.len());
            self.fifo.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.fifo.len() == per_frame {
                let mut chunk = std::mem::take(&mut self.fifo);
                self.encode(&chunk, &mut packets)?;
                chunk.clear();
                self.fifo = chunk;
            }
        }
        let mut frames = samples.chunks_exact(per_frame);
        for frame in &mut frames {
            self.encode(frame, &mut packets)?;
        }
        self.fifo.extend_from_slice(frames.remainder());
        Ok(packets)
    }

    /// Encodes what is left (padded with silence to a whole frame) and drains the encoder.
    pub(crate) fn finish(&mut self) -> Result<Vec<Packet>, RecordError> {
        let mut packets = Vec::new();
        if !self.fifo.is_empty() {
            let mut rest = std::mem::take(&mut self.fifo);
            rest.resize(self.frame_samples * self.channels, 0.0);
            self.encode(&rest, &mut packets)?;
        }
        self.encoder.send_eof()?;
        self.receive(&mut packets)?;
        Ok(packets)
    }

    fn encode(&mut self, interleaved: &[f32], out: &mut Vec<Packet>) -> Result<(), RecordError> {
        let frames = interleaved.len() / self.channels;
        if self.input.samples() != frames {
            self.input = frame::Audio::new(Sample::F32(SampleType::Packed), frames, layout_of(self.channels));
            self.input.set_rate(SAMPLE_RATE);
        }
        let bytes: &[u8] = bytemuck_cast(interleaved);
        self.input.data_mut(0)[..bytes.len()].copy_from_slice(bytes);
        self.resampler.run(&self.input, &mut self.converted)?;
        self.converted.set_pts(Some(self.next_pts));
        self.next_pts += frames as i64;
        self.encoder.send_frame(&self.converted)?;
        self.receive(out)
    }

    fn receive(&mut self, out: &mut Vec<Packet>) -> Result<(), RecordError> {
        let mut packet = Packet::empty();
        while crate::recorder::received(self.encoder.receive_packet(&mut packet))? {
            out.push(std::mem::replace(&mut packet, Packet::empty()));
        }
        Ok(())
    }
}

/// f32 samples as bytes (native endian, which is what `Sample::F32` means).
fn bytemuck_cast(samples: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding and no invalid bit patterns as bytes; the length is exact.
    unsafe { std::slice::from_raw_parts(samples.as_ptr().cast(), std::mem::size_of_val(samples)) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_codec_picks_aac_for_mp4_and_opus_for_mkv_and_webm() {
        for family in [Family::H264, Family::Hevc, Family::Av1, Family::Vp9] {
            assert_eq!(AudioCodec::auto(OutputContainer::Mp4Hybrid, family), AudioCodec::Aac);
            assert_eq!(AudioCodec::auto(OutputContainer::Mp4Fragmented, family), AudioCodec::Aac);
            assert_eq!(AudioCodec::auto(OutputContainer::Mkv, family), AudioCodec::Opus);
            assert_eq!(AudioCodec::auto(OutputContainer::WebM, family), AudioCodec::Opus);
        }
    }

    #[test]
    fn audio_packet_contents_and_timestamps_do_not_depend_on_input_chunk_sizes() {
        ffmpeg_next::init().unwrap();
        for channels in [2, 6, 8] {
            let cfg = AudioTrackConfig {
                title: String::new(),
                codec: AudioCodec::Pcm16,
                bitrate_kbps: 192,
                vbr: false,
                channels,
            };
            let samples: Vec<f32> = (0..5001 * channels).map(|i| (i % 101) as f32 / 100.0 - 0.5).collect();
            let encoded = |parts: &[usize]| {
                let mut encoder = AudioEncoder::open(&cfg, false).unwrap();
                let mut packets = Vec::new();
                let mut from = 0;
                for &frames in parts {
                    let to = from + frames * channels;
                    packets.extend(encoder.push(&samples[from..to]).unwrap());
                    from = to;
                }
                assert_eq!(from, samples.len());
                packets.extend(encoder.finish().unwrap());
                packets.into_iter().map(|p| (p.pts(), p.duration(), p.data().unwrap().to_vec())).collect::<Vec<_>>()
            };
            let whole = encoded(&[5001]);
            assert_eq!(encoded(&[0, 1, 479, 0, 480, 961, 3, 2000, 1077]), whole);
        }
    }
}
