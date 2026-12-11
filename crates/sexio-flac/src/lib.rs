//! Streaming FLAC with statically bundled libFLAC 1.5.0, including PCM32.
//! FFI callbacks are synchronous. Their client pointer refers to an owned Box
//! that remains stable until the codec is deleted. No callback retains slices.

use libflac_sys as flac;
use sexio::{AudioMetadata, AudioSpec, InterleavedChunk, MetadataEntry, MetadataKey, WriteReport};
use sexq::{OverflowPolicy, Q1_63, RoundingMode};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::ptr;

pub const BACKEND: &str = "sexio-flac (bundled static libFLAC 1.5.0)";
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const KEYS: [(MetadataKey, &str); 10] = [
    (MetadataKey::Title, "TITLE"),
    (MetadataKey::Artist, "ARTIST"),
    (MetadataKey::Album, "ALBUM"),
    (MetadataKey::Date, "DATE"),
    (MetadataKey::Comment, "COMMENT"),
    (MetadataKey::Copyright, "COPYRIGHT"),
    (MetadataKey::Software, "ENCODER"),
    (MetadataKey::License, "LICENSE"),
    (MetadataKey::TrackNumber, "TRACKNUMBER"),
    (MetadataKey::Genre, "GENRE"),
];

struct Context {
    file: File,
    error: Option<String>,
    spec: Option<AudioSpec>,
    metadata: Vec<MetadataEntry>,
    samples: VecDeque<Q1_63>,
    decoded_frames: u64,
    total_frames: u64,
}
impl Context {
    fn new(file: File) -> Self {
        Self {
            file,
            error: None,
            spec: None,
            metadata: Vec::new(),
            samples: VecDeque::new(),
            decoded_frames: 0,
            total_frames: 0,
        }
    }
    fn check(&self) -> Result<()> {
        if let Some(error) = &self.error {
            return Err(error.clone().into());
        }
        Ok(())
    }
}

// SAFETY for callbacks below: libFLAC supplies valid buffers for the stated
// lengths and the live boxed Context. Callbacks neither unwind nor retain them.
unsafe extern "C" fn encode_write(
    _: *const flac::FLAC__StreamEncoder,
    bytes: *const u8,
    count: usize,
    _: u32,
    _: u32,
    data: *mut c_void,
) -> u32 {
    unsafe {
        let context = &mut *data.cast::<Context>();
        match context
            .file
            .write_all(std::slice::from_raw_parts(bytes, count))
        {
            Ok(()) => 0,
            Err(error) => {
                context.error = Some(error.to_string());
                1
            }
        }
    }
}
unsafe extern "C" fn encode_seek(
    _: *const flac::FLAC__StreamEncoder,
    offset: u64,
    data: *mut c_void,
) -> u32 {
    unsafe {
        let context = &mut *data.cast::<Context>();
        match context.file.seek(SeekFrom::Start(offset)) {
            Ok(_) => 0,
            Err(error) => {
                context.error = Some(error.to_string());
                1
            }
        }
    }
}
unsafe extern "C" fn encode_tell(
    _: *const flac::FLAC__StreamEncoder,
    offset: *mut u64,
    data: *mut c_void,
) -> u32 {
    unsafe {
        let context = &mut *data.cast::<Context>();
        match context.file.stream_position() {
            Ok(position) => {
                *offset = position;
                0
            }
            Err(error) => {
                context.error = Some(error.to_string());
                1
            }
        }
    }
}
unsafe extern "C" fn decode_read(
    _: *const flac::FLAC__StreamDecoder,
    buffer: *mut u8,
    bytes: *mut usize,
    data: *mut c_void,
) -> u32 {
    unsafe {
        let context = &mut *data.cast::<Context>();
        if *bytes == 0 {
            return 2;
        }
        let buffer = std::slice::from_raw_parts_mut(buffer, *bytes);
        loop {
            match context.file.read(buffer) {
                Ok(count) => {
                    *bytes = count;
                    return if count == 0 { 1 } else { 0 };
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    context.error = Some(error.to_string());
                    *bytes = 0;
                    return 2;
                }
            }
        }
    }
}
unsafe extern "C" fn decode_write(
    _: *const flac::FLAC__StreamDecoder,
    frame: *const flac::FLAC__Frame,
    buffers: *const *const i32,
    data: *mut c_void,
) -> u32 {
    unsafe {
        let context = &mut *data.cast::<Context>();
        let header = &(*frame).header;
        let Some(spec) = context.spec else {
            context.error = Some("FLAC missing STREAMINFO".into());
            return 1;
        };
        if header.channels != u32::from(spec.channels)
            || header.bits_per_sample != u32::from(spec.bits_per_sample)
            || header.sample_rate != spec.sample_rate
            || header.blocksize > 65535
        {
            context.error = Some("FLAC frame format changed".into());
            return 1;
        }
        let frames = header.blocksize as usize;
        let channels = usize::from(spec.channels);
        if let Err(error) = context.samples.try_reserve(frames * channels) {
            context.error = Some(error.to_string());
            return 1;
        }
        let planes = std::slice::from_raw_parts(buffers, channels);
        for frame in 0..frames {
            for plane in planes {
                let sample = *plane.add(frame);
                context.samples.push_back(Q1_63::from_raw(
                    i64::from(sample) << (64 - spec.bits_per_sample),
                ));
            }
        }
        let Some(total) = context.decoded_frames.checked_add(frames as u64) else {
            context.error = Some("FLAC frame count overflow".into());
            return 1;
        };
        context.decoded_frames = total;
        0
    }
}
unsafe extern "C" fn decode_metadata(
    _: *const flac::FLAC__StreamDecoder,
    metadata: *const flac::FLAC__StreamMetadata,
    data: *mut c_void,
) {
    unsafe {
        let context = &mut *data.cast::<Context>();
        match (*metadata).type_ {
            0 => {
                let info = (*metadata).data.stream_info;
                let spec = AudioSpec {
                    channels: info.channels as u16,
                    sample_rate: info.sample_rate,
                    bits_per_sample: info.bits_per_sample as u16,
                };
                if !(1..=8).contains(&spec.channels)
                    || !(4..=32).contains(&spec.bits_per_sample)
                    || spec.validate().is_err()
                {
                    context.error = Some("invalid FLAC STREAMINFO".into());
                    return;
                }
                context.spec = Some(spec);
                context.total_frames = info.total_samples;
            }
            4 => {
                let comments = (*metadata).data.vorbis_comment;
                for index in 0..comments.num_comments as usize {
                    let entry = &*comments.comments.add(index);
                    if entry.length == 0 {
                        continue;
                    }
                    let bytes = std::slice::from_raw_parts(entry.entry, entry.length as usize);
                    let Ok(text) = std::str::from_utf8(bytes) else {
                        context.error = Some("FLAC comment is not UTF-8".into());
                        return;
                    };
                    if let Some((name, value)) = text.split_once('=')
                        && let Some((key, _)) = KEYS
                            .iter()
                            .find(|(_, candidate)| name.eq_ignore_ascii_case(candidate))
                        && !context.metadata.iter().any(|entry| entry.key == *key)
                    {
                        context.metadata.push(MetadataEntry {
                            key: *key,
                            value: value.to_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }
}
unsafe extern "C" fn decode_error(
    _: *const flac::FLAC__StreamDecoder,
    status: u32,
    data: *mut c_void,
) {
    unsafe {
        (*data.cast::<Context>()).error = Some(format!("FLAC decoder error {status}"));
    }
}

pub struct FlacReader {
    decoder: *mut flac::FLAC__StreamDecoder,
    context: Box<Context>,
    spec: AudioSpec,
    metadata: AudioMetadata,
    eof: bool,
}
impl FlacReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut context = Box::new(Context::new(File::open(path)?));
        // SAFETY: each codec is uniquely owned; context is stable through Drop.
        unsafe {
            let decoder = flac::FLAC__stream_decoder_new();
            if decoder.is_null() {
                return Err("could not allocate FLAC decoder".into());
            }
            flac::FLAC__stream_decoder_set_md5_checking(decoder, 1);
            flac::FLAC__stream_decoder_set_metadata_respond(decoder, 4);
            let status = flac::FLAC__stream_decoder_init_stream(
                decoder,
                Some(decode_read),
                None,
                None,
                None,
                None,
                Some(decode_write),
                Some(decode_metadata),
                Some(decode_error),
                (&mut *context as *mut Context).cast(),
            );
            if status != 0
                || flac::FLAC__stream_decoder_process_until_end_of_metadata(decoder) == 0
                || context.error.is_some()
                || context.spec.is_none()
            {
                flac::FLAC__stream_decoder_delete(decoder);
                return Err(context
                    .error
                    .unwrap_or_else(|| "invalid FLAC metadata".into())
                    .into());
            }
            let spec = context.spec.ok_or("FLAC missing STREAMINFO")?;
            let metadata = AudioMetadata::new(context.metadata.clone());
            Ok(Self {
                decoder,
                context,
                spec,
                metadata,
                eof: false,
            })
        }
    }
    pub const fn spec(&self) -> AudioSpec {
        self.spec
    }
    pub fn metadata(&self) -> &AudioMetadata {
        &self.metadata
    }
    pub fn read_frames(&mut self, maximum: usize) -> Result<InterleavedChunk> {
        self.context.check()?;
        let mut chunk = InterleavedChunk::default();
        let channels = usize::from(self.spec.channels);
        maximum
            .checked_mul(channels)
            .ok_or("FLAC requested sample count overflow")?;
        while chunk.frames < maximum {
            if !self.context.samples.is_empty() {
                let frames = (maximum - chunk.frames).min(self.context.samples.len() / channels);
                chunk.samples.try_reserve(frames * channels)?;
                chunk
                    .samples
                    .extend(self.context.samples.drain(..frames * channels));
                chunk.frames += frames;
            } else if self.eof {
                break;
            } else {
                // SAFETY: the live decoder calls only our synchronous callbacks.
                unsafe {
                    if flac::FLAC__stream_decoder_process_single(self.decoder) == 0 {
                        self.context
                            .error
                            .get_or_insert("FLAC decoding failed".into());
                    }
                    if flac::FLAC__stream_decoder_get_state(self.decoder) == 4 {
                        self.eof = true;
                        if flac::FLAC__stream_decoder_finish(self.decoder) == 0
                            || (self.context.total_frames != 0
                                && self.context.decoded_frames != self.context.total_frames)
                        {
                            self.context
                                .error
                                .get_or_insert("FLAC truncated stream or MD5 mismatch".into());
                        }
                    }
                }
                self.context.check()?;
            }
        }
        Ok(chunk)
    }
}
impl Drop for FlacReader {
    fn drop(&mut self) {
        // SAFETY: uniquely owned codec; delete before dropping callback context.
        unsafe {
            flac::FLAC__stream_decoder_delete(self.decoder);
        }
    }
}

pub struct FlacWriter {
    encoder: *mut flac::FLAC__StreamEncoder,
    comments: *mut flac::FLAC__StreamMetadata,
    context: Box<Context>,
    spec: AudioSpec,
    report: WriteReport,
}
impl FlacWriter {
    pub fn create(path: &Path, spec: AudioSpec, metadata: &AudioMetadata) -> Result<Self> {
        spec.validate()?;
        if spec.channels > 8 || spec.bits_per_sample < 4 {
            return Err("FLAC supports 1..8 channels and 4..32 bits".into());
        }
        let mut keys = std::collections::HashSet::new();
        for entry in metadata.entries() {
            if !keys.insert(entry.key) {
                return Err("duplicate FLAC metadata key".into());
            }
        }
        let mut writer = Self {
            encoder: ptr::null_mut(),
            comments: ptr::null_mut(),
            context: Box::new(Context::new(File::create(path)?)),
            spec,
            report: WriteReport::default(),
        };
        // SAFETY: codecs and metadata objects are uniquely owned and released in Drop.
        unsafe {
            writer.encoder = flac::FLAC__stream_encoder_new();
            writer.comments = flac::FLAC__metadata_object_new(4);
            if writer.encoder.is_null() || writer.comments.is_null() {
                return Err("could not allocate FLAC encoder".into());
            }
            for entry in metadata.entries() {
                let name = KEYS
                    .iter()
                    .find(|(key, _)| key == &entry.key)
                    .ok_or("unknown metadata key")?
                    .1;
                let mut bytes = format!("{name}={}", entry.value).into_bytes();
                let comment = flac::FLAC__StreamMetadata_VorbisComment_Entry {
                    length: u32::try_from(bytes.len())?,
                    entry: bytes.as_mut_ptr(),
                };
                if flac::FLAC__metadata_object_vorbiscomment_append_comment(
                    writer.comments,
                    comment,
                    1,
                ) == 0
                {
                    return Err("could not copy FLAC metadata".into());
                }
            }
            let encoder = writer.encoder;
            if flac::FLAC__stream_encoder_set_streamable_subset(encoder, 0) == 0
                || flac::FLAC__stream_encoder_set_channels(encoder, u32::from(spec.channels)) == 0
                || flac::FLAC__stream_encoder_set_bits_per_sample(
                    encoder,
                    u32::from(spec.bits_per_sample),
                ) == 0
                || flac::FLAC__stream_encoder_set_sample_rate(encoder, spec.sample_rate) == 0
                || flac::FLAC__stream_encoder_set_compression_level(encoder, 5) == 0
                || flac::FLAC__stream_encoder_set_blocksize(encoder, 4096) == 0
                || flac::FLAC__stream_encoder_set_verify(encoder, 1) == 0
                || flac::FLAC__stream_encoder_set_metadata(encoder, &mut writer.comments, 1) == 0
            {
                return Err("FLAC encoder configuration failed".into());
            }
            if flac::FLAC__stream_encoder_init_stream(
                encoder,
                Some(encode_write),
                Some(encode_seek),
                Some(encode_tell),
                None,
                (&mut *writer.context as *mut Context).cast(),
            ) != 0
            {
                return Err("FLAC encoder initialization failed".into());
            }
        }
        writer.context.check()?;
        Ok(writer)
    }
    pub fn write_signed_pcm_frames(&mut self, samples: &[i64]) -> Result<()> {
        self.context.check()?;
        let channels = usize::from(self.spec.channels);
        if !samples.len().is_multiple_of(channels) {
            return Err("FLAC partial frame".into());
        }
        // Validate the whole block before any bytes or codec state are changed.
        for sample in samples {
            Q1_63::from_signed_pcm(*sample, u32::from(self.spec.bits_per_sample))?;
        }
        let total = self
            .report
            .frames
            .checked_add((samples.len() / channels) as u64)
            .ok_or("FLAC frame count overflow")?;
        if total >= 1_u64 << 36 {
            return Err("FLAC duration exceeds STREAMINFO representation".into());
        }
        for block in samples.chunks(4096 * channels) {
            let pcm = block
                .iter()
                .map(|sample| *sample as i32)
                .collect::<Vec<_>>();
            // SAFETY: PCM is range/frame validated and lives through the call.
            if unsafe {
                flac::FLAC__stream_encoder_process_interleaved(
                    self.encoder,
                    pcm.as_ptr(),
                    (pcm.len() / channels) as u32,
                )
            } == 0
            {
                self.context
                    .error
                    .get_or_insert("FLAC encode/verification failed".into());
            }
            self.context.check()?;
        }
        self.report.frames = total;
        Ok(())
    }
    pub fn write_frames(
        &mut self,
        samples: &[Q1_63],
        rounding: RoundingMode,
        overflow: OverflowPolicy,
    ) -> Result<()> {
        let pcm = samples
            .iter()
            .map(|sample| {
                sample.to_signed_pcm(u32::from(self.spec.bits_per_sample), rounding, overflow)
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let saturated = pcm.iter().filter(|sample| sample.saturated).count() as u64;
        let total = self
            .report
            .saturated_samples
            .checked_add(saturated)
            .ok_or("FLAC clipping counter overflow")?;
        self.write_signed_pcm_frames(
            &pcm.into_iter()
                .map(|sample| sample.value)
                .collect::<Vec<_>>(),
        )?;
        self.report.saturated_samples = total;
        Ok(())
    }
    pub fn finalize(self) -> Result<WriteReport> {
        self.context.check()?;
        // SAFETY: finish flushes pending frames and rewrites STREAMINFO using
        // our seek callbacks; no output is published before successful return.
        if unsafe { flac::FLAC__stream_encoder_finish(self.encoder) } == 0 {
            return Err("FLAC finalization/verification failed".into());
        }
        self.context.check()?;
        self.context.file.sync_all()?;
        Ok(self.report)
    }
}
impl Drop for FlacWriter {
    fn drop(&mut self) {
        // SAFETY: delete codec before metadata and callback context.
        unsafe {
            if !self.encoder.is_null() {
                flac::FLAC__stream_encoder_delete(self.encoder);
            }
            if !self.comments.is_null() {
                flac::FLAC__metadata_object_delete(self.comments);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct Temp(std::path::PathBuf);
    impl Temp {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!(
                "sex-flac-{}-{}.flac",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )))
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    fn codes(bits: u16, channels: u16, frames: usize) -> Vec<i64> {
        let peak = 1_i64 << (bits - 1);
        (0..frames * usize::from(channels))
            .map(|i| match i % 7 {
                0 => -peak,
                1 => peak - 1,
                2 => -1,
                3 => 1,
                4 => 0,
                _ => ((i as i64 * 1_664_525 + 101) & (2 * peak - 1)) - peak,
            })
            .collect()
    }
    #[test]
    fn all_widths_channels_endpoints_metadata_and_chunks_roundtrip_exactly() {
        for bits in [4, 8, 16, 24, 32] {
            for channels in [1, 2, 8] {
                for frames in [0, 1, 4097] {
                    let temp = Temp::new();
                    let spec = AudioSpec {
                        channels,
                        sample_rate: 8_000,
                        bits_per_sample: bits,
                    };
                    let metadata = AudioMetadata::new(vec![MetadataEntry {
                        key: MetadataKey::Title,
                        value: "FLAC: бит-в-бит 🎵".into(),
                    }]);
                    let input = codes(bits, channels, frames);
                    let mut writer = FlacWriter::create(&temp.0, spec, &metadata).unwrap();
                    for block in input.chunks(137 * usize::from(channels)) {
                        writer.write_signed_pcm_frames(block).unwrap();
                    }
                    assert_eq!(writer.finalize().unwrap().frames, frames as u64);
                    let mut reader = FlacReader::open(&temp.0).unwrap();
                    assert_eq!(reader.spec(), spec);
                    assert_eq!(reader.metadata(), &metadata);
                    assert_eq!(reader.read_frames(0).unwrap().frames, 0);
                    let mut actual = Vec::new();
                    loop {
                        let chunk = reader.read_frames(31).unwrap();
                        if chunk.frames == 0 {
                            break;
                        }
                        actual.extend(chunk.samples.into_iter().map(|sample| {
                            sample
                                .to_signed_pcm(
                                    u32::from(bits),
                                    RoundingMode::NearestTiesToEven,
                                    OverflowPolicy::Error,
                                )
                                .unwrap()
                                .value
                        }));
                    }
                    assert_eq!(
                        actual, input,
                        "bits={bits}, channels={channels}, frames={frames}"
                    );
                }
            }
        }
    }
    #[test]
    fn encoded_bytes_do_not_depend_on_input_chunks_and_corruption_is_rejected() {
        let spec = AudioSpec {
            channels: 2,
            sample_rate: 44_100,
            bits_per_sample: 32,
        };
        let input = codes(32, 2, 8193);
        let mut baseline = None;
        for block in [1, 137, 4096] {
            let temp = Temp::new();
            let mut writer = FlacWriter::create(&temp.0, spec, &AudioMetadata::default()).unwrap();
            for block in input.chunks(block * 2) {
                writer.write_signed_pcm_frames(block).unwrap();
            }
            writer.finalize().unwrap();
            let mut bytes = std::fs::read(&temp.0).unwrap();
            if let Some(expected) = &baseline {
                assert_eq!(&bytes, expected);
            }
            baseline = Some(bytes.clone());
            let mut wrong_md5 = bytes.clone();
            wrong_md5[26] ^= 1; // STREAMINFO audio MD5; frames and CRCs remain valid.
            std::fs::write(&temp.0, wrong_md5).unwrap();
            let mut reader = FlacReader::open(&temp.0).unwrap();
            assert!(reader.read_frames(usize::MAX / 4).is_err());
            drop(reader);
            bytes.truncate(bytes.len() - 3);
            std::fs::write(&temp.0, bytes).unwrap();
            let mut reader = FlacReader::open(&temp.0).unwrap();
            assert!(reader.read_frames(usize::MAX / 4).is_err());
            assert!(reader.read_frames(1).is_err());
        }
    }
}
