//! Native Opus decoding via Symphonia and `symphonia-opus`.
//!
//! rodio 0.19 can decode MP3, FLAC, Vorbis and WAV, but not Opus. Opus files
//! (Ogg Opus) are decoded here as a rodio `Source` producing the same i16
//! interleaved PCM that rodio's own decoder produces. The rest of the audio
//! path is unchanged: `AudioFileSource` picks the Opus source for `.opus`
//! files (and as a fallback for Ogg files that rodio cannot open).

use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::Duration as StdDuration;

use log::warn;
use rodio::source::SeekError;
use rodio::Source;
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::codecs::CodecParameters;
use symphonia::core::common::Tier;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{
    FormatOptions, FormatReader, SeekMode, SeekTo, TrackType,
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{Time, TimeBase};
use symphonia_opus::OpusDecoder;

/// Number of consecutive packet decode errors tolerated before giving up,
/// matching rodio's own Symphonia decoder.
const MAX_DECODE_RETRIES: usize = 3;

/// A rodio `Source` that decodes one Ogg Opus stream lazily, one packet at a
/// time. It emits interleaved signed 16-bit PCM at the decoder's output rate
/// (48 kHz for Opus) and supports sample-accurate seeking.
pub struct OpusSource {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: TimeBase,
    channels: u16,
    sample_rate: u32,
    total_duration: Option<StdDuration>,
    /// Interleaved samples of the packet decoded last (after trim/skip).
    samples: Vec<i16>,
    /// Read cursor into `samples`.
    pos: usize,
    eof: bool,
}

struct DecodedPacket {
    samples: Vec<i16>,
    valid_frames: usize,
}

impl OpusSource {
    pub fn open(path: &str) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| format!("file: {e}"))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        hint.with_extension("opus");

        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("opus: cannot read container: {e}"))?;

        let (track_id, audio_params, time_base, total_duration) = {
            let track = format
                .default_track(TrackType::Audio)
                .or_else(|| format.first_track(TrackType::Audio))
                .ok_or_else(|| "opus: no audio track".to_string())?;
            let audio = match &track.codec_params {
                Some(CodecParameters::Audio(params)) => params.clone(),
                _ => return Err("opus: audio track has no codec parameters".to_string()),
            };
            let time_base = track
                .time_base
                .or_else(|| {
                    audio
                        .sample_rate
                        .and_then(TimeBase::try_from_recip)
                })
                .unwrap_or_else(|| TimeBase::try_new(1, 48_000).expect("non-zero timebase"));
            let duration = track
                .duration
                .and_then(|d| time_base.calc_duration(d))
                .map(|t| StdDuration::from_secs_f64(t.as_secs_f64().max(0.0)));
            (track.id, audio, time_base, duration)
        };

        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder_at_tier::<OpusDecoder>(Tier::Fallback);
        let decoder = registry
            .make_audio_decoder(&audio_params, &AudioDecoderOptions::default())
            .map_err(|e| format!("opus: cannot create decoder: {e}"))?;

        let params = decoder.codec_params();
        let sample_rate = params.sample_rate.unwrap_or(48_000);
        let channels = params
            .channels
            .as_ref()
            .map(|c| c.count() as u16)
            .filter(|&c| c > 0)
            .unwrap_or(2);

        Ok(Self {
            format,
            decoder,
            track_id,
            time_base,
            channels,
            sample_rate,
            total_duration,
            samples: Vec::new(),
            pos: 0,
            eof: false,
        })
    }

    /// Convert a Symphonia timebase duration (in ticks) to output frames.
    fn ticks_to_frames(&self, ticks: u64) -> usize {
        let numer = u128::from(self.time_base.numer.get());
        let denom = u128::from(self.time_base.denom.get());
        let frames = (u128::from(ticks) * u128::from(self.sample_rate) * numer
            + denom / 2)
            / denom;
        frames.min(usize::MAX as u128) as usize
    }

    /// Decode one demuxed packet, apply the container's gapless trim
    /// (encoder delay/padding) and return the remaining interleaved samples.
    fn decode_packet(&mut self, packet: &symphonia::core::packet::Packet) -> Result<Option<DecodedPacket>, String> {
        let start_trim = self.ticks_to_frames(packet.trim_start.get());
        let end_trim = self.ticks_to_frames(packet.trim_end.get());

        let (mut samples, ch, rate) = {
            let decoded = self.decoder.decode(packet).map_err(|e| e.to_string())?;
            let ch = decoded.spec().channels().count() as u16;
            let rate = decoded.spec().rate();
            let mut buf: Vec<i16> = Vec::new();
            decoded.copy_to_vec_interleaved::<i16>(&mut buf);
            (buf, ch, rate)
        };
        if ch == 0 {
            return Ok(None);
        }
        if ch != self.channels {
            self.channels = ch;
        }
        if rate != self.sample_rate {
            self.sample_rate = rate;
        }

        let ch_usize = ch as usize;
        let total_frames = samples.len() / ch_usize;
        let start = start_trim.min(total_frames);
        let end = end_trim.min(total_frames - start);
        let valid_frames = total_frames - start - end;
        if valid_frames == 0 {
            return Ok(None);
        }
        let from = start * ch_usize;
        let to = (start + valid_frames) * ch_usize;
        samples.truncate(to);
        if from > 0 {
            samples.drain(0..from);
        }
        Ok(Some(DecodedPacket {
            samples,
            valid_frames,
        }))
    }

    /// Decode packets until one produces PCM. Returns false at EOF/on a fatal
    /// stream error.
    fn fill_next(&mut self) -> bool {
        if self.eof {
            return false;
        }
        let mut errors = 0usize;
        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => {
                    self.eof = true;
                    return false;
                }
                Err(e) => {
                    warn!("opus: reading packet failed: {e}");
                    self.eof = true;
                    return false;
                }
            };
            if packet.track_id != self.track_id {
                continue;
            }
            match self.decode_packet(&packet) {
                Ok(Some(decoded)) => {
                    self.samples = decoded.samples;
                    self.pos = 0;
                    return true;
                }
                Ok(None) => continue,
                Err(e) => {
                    warn!("opus: decode failed: {e}");
                    errors += 1;
                    if errors > MAX_DECODE_RETRIES {
                        self.eof = true;
                        return false;
                    }
                }
            }
        }
    }
}

impl Iterator for OpusSource {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        if self.pos >= self.samples.len() && !self.fill_next() {
            return None;
        }
        let sample = self.samples.get(self.pos).copied();
        if sample.is_some() {
            self.pos += 1;
        }
        sample
    }
}

impl Source for OpusSource {
    fn current_frame_len(&self) -> Option<usize> {
        if self.pos < self.samples.len() {
            Some(self.samples.len() - self.pos)
        } else {
            None
        }
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn total_duration(&self) -> Option<StdDuration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: StdDuration) -> Result<(), SeekError> {
        let mut target = pos.as_secs_f64().max(0.0);
        if let Some(total) = self.total_duration {
            let total_secs = total.as_secs_f64();
            if total_secs > 0.0 && target >= total_secs {
                target = (total_secs - 0.001).max(0.0);
            }
        }
        let time = Time::try_from_secs_f64(target).ok_or(SeekError::NotSupported {
            underlying_source: "opus",
        })?;
        let target_ts = self
            .time_base
            .calc_timestamp(time)
            .map(|t| t.get())
            .unwrap_or(0);

        self.format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(|e| SeekError::Other(Box::new(e)))?;
        self.decoder.reset();
        self.samples.clear();
        self.pos = 0;
        self.eof = false;

        loop {
            let packet = match self.format.next_packet() {
                Ok(Some(packet)) => packet,
                Ok(None) => return Ok(()),
                Err(e) => return Err(SeekError::Other(Box::new(e))),
            };
            if packet.track_id != self.track_id {
                continue;
            }
            let packet_start_ts = packet
                .pts
                .get()
                .saturating_add(packet.trim_start.get() as i64);
            match self.decode_packet(&packet) {
                Ok(Some(mut decoded)) => {
                    let skip_frames = if target_ts <= packet_start_ts {
                        0
                    } else {
                        self.ticks_to_frames((target_ts - packet_start_ts) as u64)
                    };
                    if skip_frames >= decoded.valid_frames {
                        continue;
                    }
                    if skip_frames > 0 {
                        let ch = self.channels as usize;
                        decoded.samples.drain(0..skip_frames * ch);
                    }
                    self.samples = decoded.samples;
                    self.pos = 0;
                    return Ok(());
                }
                Ok(None) => continue,
                Err(e) => {
                    return Err(SeekError::Other(Box::new(std::io::Error::other(e))))
                }
            }
        }
    }
}

/// File source used by the audio thread and duration probe. Standard formats
/// go through rodio's decoder; Opus goes through [`OpusSource`].
pub enum AudioFileSource {
    Standard(rodio::Decoder<BufReader<File>>),
    Opus(OpusSource),
}

/// Open `path` as a playable source. `.opus` always uses the Opus decoder.
/// For `.ogg`/`.oga`, rodio is tried first and Opus is used as a fallback so
/// Ogg files carrying an Opus stream also play.
pub fn open(path: &str) -> Result<AudioFileSource, String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "opus" {
        return Ok(AudioFileSource::Opus(OpusSource::open(path)?));
    }

    let file = File::open(path).map_err(|e| format!("file: {e}"))?;
    match rodio::Decoder::new(BufReader::new(file)) {
        Ok(decoder) => Ok(AudioFileSource::Standard(decoder)),
        Err(e) => {
            if ext == "ogg" || ext == "oga" {
                if let Ok(opus) = OpusSource::open(path) {
                    return Ok(AudioFileSource::Opus(opus));
                }
            }
            Err(format!("decode: {e}"))
        }
    }
}

impl Iterator for AudioFileSource {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        match self {
            AudioFileSource::Standard(d) => d.next(),
            AudioFileSource::Opus(o) => o.next(),
        }
    }
}

impl Source for AudioFileSource {
    fn current_frame_len(&self) -> Option<usize> {
        match self {
            AudioFileSource::Standard(d) => d.current_frame_len(),
            AudioFileSource::Opus(o) => o.current_frame_len(),
        }
    }

    fn channels(&self) -> u16 {
        match self {
            AudioFileSource::Standard(d) => d.channels(),
            AudioFileSource::Opus(o) => o.channels(),
        }
    }

    fn sample_rate(&self) -> u32 {
        match self {
            AudioFileSource::Standard(d) => d.sample_rate(),
            AudioFileSource::Opus(o) => o.sample_rate(),
        }
    }

    fn total_duration(&self) -> Option<StdDuration> {
        match self {
            AudioFileSource::Standard(d) => d.total_duration(),
            AudioFileSource::Opus(o) => o.total_duration(),
        }
    }

    fn try_seek(&mut self, pos: StdDuration) -> Result<(), SeekError> {
        match self {
            AudioFileSource::Standard(d) => d.try_seek(pos),
            AudioFileSource::Opus(o) => o.try_seek(pos),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Generate a short Opus file with ffmpeg when available and verify that
    /// the decoder produces PCM, reports a duration, and can seek.
    #[test]
    fn decodes_ogg_opus_when_ffmpeg_available() {
        let dir = std::env::temp_dir().join(format!(
            "sjnopus-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tone.opus");
        let generated = std::process::Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=0.5",
                "-c:a",
                "libopus",
            ])
            .arg(&path)
            .status();
        let ok = generated.map(|s| s.success()).unwrap_or(false);
        if !ok {
            eprintln!("ffmpeg unavailable; skipping Opus decode test");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        // Import validation and tags go through lofty; Opus files must pass
        // that gate and support a tag round-trip like the other formats.
        lofty::read_from_path(&path).expect("lofty must recognize Ogg Opus");
        let tags = crate::metadata::TrackTags {
            title: Some("Opus Title".to_string()),
            ..Default::default()
        };
        crate::metadata::write_file_tags(path.to_str().unwrap(), &tags).unwrap();
        let read = crate::metadata::read_file_tags(path.to_str().unwrap()).unwrap();
        assert_eq!(read.title.as_deref(), Some("Opus Title"));

        let mut source = open(path.to_str().unwrap()).unwrap();
        assert_eq!(source.channels(), 1);
        assert_eq!(source.sample_rate(), 48_000);
        let dur = source.total_duration().unwrap();
        assert!(dur.as_secs_f64() > 0.4 && dur.as_secs_f64() < 0.6, "{dur:?}");

        let first: Vec<i16> = source.by_ref().take(4800).collect();
        assert_eq!(first.len(), 4800);
        assert!(first.iter().any(|&s| s != 0), "decoded output is silent");

        source.try_seek(StdDuration::from_millis(250)).unwrap();
        let after_seek: Vec<i16> = source.by_ref().take(2400).collect();
        assert_eq!(after_seek.len(), 2400);
        assert!(after_seek.iter().any(|&s| s != 0), "seeked output is silent");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
