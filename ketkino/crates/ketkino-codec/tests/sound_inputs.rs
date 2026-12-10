//! KDCP Phase 11 (sound inputs), S0: every sound format KDCP must take, decoded by us and by
//! ffmpeg and compared. Lossless formats must match exactly, lossy ones by at least 70 dB SNR.
//!
//! `cargo test -p ketkino-codec --test sound_inputs -- --ignored --nocapture survey` prints the
//! whole table, including the formats that don't work yet (`Gap` in `FILES`).

use ketkino_codec::{Frame, HwPolicy};
use ketkino_core::{FileSource, SampleFormat, StreamKind};
use ketkino_testkit::{Tool, corpus_dir, ffmpeg_rawaudio_with, require_tool, snr_f32le};
use std::sync::Arc;

/// The bar for lossy formats against ffmpeg's decoder (plan.md Phase 11, S0).
const LOSSY_DB: f64 = 70.0;

#[derive(Clone, Copy, Debug)]
enum Bar {
    /// Same samples as ffmpeg (after conversion to f32).
    Exact,
    /// SNR against ffmpeg; `edge` sample frames at each end are left out (decoders differ there,
    /// for example MP3's bit reservoir at the start).
    Lossy { edge: usize },
    /// For quiet real-world AC-3 / E-AC-3 mixes: decoders fill zero-bit mantissas with their own
    /// random dither, which swamps a signal-relative SNR when the mix is far below full scale. The
    /// difference must be at least `db` below a full-scale sine instead.
    Dithered { db: f64 },
}

/// Where a file stands today.
#[derive(Clone, Copy, Debug)]
enum Status {
    /// Must meet its bar.
    Works,
    /// Fails today, with the Phase 11 task that fixes it and what goes wrong. When the task lands,
    /// `known_gaps_still_fail` fails until the entry becomes `Works`.
    Gap(&'static str),
}
use Status::{Gap, Works};

/// (corpus file, bar, status). The comment above each group is the Phase 11 task for the format.
const FILES: &[(&str, Bar, Status)] = &[
    // PCM (S2)
    ("gen/pcm_u8_mono.wav", Bar::Exact, Works),
    ("gen/pcm_f32_51.wav", Bar::Exact, Works),
    ("gen/pcm_f64_stereo.wav", Bar::Exact, Works),
    ("gen/pcm_s24_71.wav", Bar::Exact, Works),
    ("gen/pcm_s24_rf64.wav", Bar::Exact, Works),
    ("gen/sync_quad.wav", Bar::Exact, Works),
    ("gen/sync_50.wav", Bar::Exact, Works),
    ("gen/bwf_10h.wav", Bar::Exact, Works),
    ("gen/pcm_in24_51.mov", Bar::Exact, Works),
    ("gen/pcm_twos_stereo.mov", Bar::Exact, Works),
    ("gen/sync_51.wav", Bar::Exact, Works),
    ("gen/sync_51_pcm.mov", Bar::Exact, Works),
    // MP3 (S3)
    ("gen/mp3_mpeg2_22k_mono.mp3", Bar::Lossy { edge: 2 * 576 }, Works),
    ("gen/mp3_mpeg25_8k_mono.mp3", Bar::Lossy { edge: 2 * 576 }, Works),
    ("gen/mp3_id3_cover.mp3", Bar::Lossy { edge: 2 * 1152 }, Works),
    ("gen/sync_stereo_44k.wav", Bar::Exact, Works),
    ("gen/sync_stereo.mp3", Bar::Lossy { edge: 2 * 1152 }, Works),
    ("gen/sync_stereo_44k.mp3", Bar::Lossy { edge: 2 * 1152 }, Works),
    ("gen/sync_stereo_22k.mp3", Bar::Lossy { edge: 2 * 576 }, Works),
    // AAC (S4)
    ("gen/aac_51.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/aac_71.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/aac_44k.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/aac_adts.aac", Bar::Lossy { edge: 0 }, Works),
    ("gen/sync_51_aac.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/heaac_v1_stereo.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/heaac_v2_stereo.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/heaac_v1_51.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/heaac_v1_adts.aac", Bar::Lossy { edge: 0 }, Works),
    ("gen/sync_51_heaac.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/aac_afconvert.m4a", Bar::Lossy { edge: 0 }, Works),
    ("gen/heaac_afconvert.m4a", Bar::Lossy { edge: 0 }, Works),
    // ALAC (S5)
    ("gen/alac_stereo16.m4a", Bar::Exact, Works),
    ("gen/alac_51_24.m4a", Bar::Exact, Works),
    ("gen/alac_stereo.caf", Bar::Exact, Works),
    ("gen/sync_51_alac.m4a", Bar::Exact, Works),
    ("gen/pcm24be_51.caf", Bar::Exact, Works),
    ("gen/alac_51.caf", Bar::Exact, Works),
    ("gen/aac_stereo.caf", Bar::Lossy { edge: 0 }, Works),
    // AC-3 (S6)
    ("gen/ac3_mono.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_ltrt_dialnorm27.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_30.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_21.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_quad.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_51.ac3", Bar::Lossy { edge: 0 }, Works),
    ("gen/ac3_51.mp4", Bar::Lossy { edge: 0 }, Works),
    ("fate/ac3/monsters_inc_5.1_448.ac3", Bar::Dithered { db: 60.0 }, Works),
    ("gen/sync_51.ac3", Bar::Lossy { edge: 0 }, Works),
    // E-AC-3 (S7)
    ("fate/eac3/the_great_wall_7.1.eac3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("fate/eac3/coupling_aht.ec3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("fate/eac3/csi_miami_5.1_256_spx_small.eac3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("fate/eac3/csi_miami_stereo_128_spx_small.eac3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("fate/eac3/matrix2_commentary1_stereo_192_small.eac3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("fate/eac3/serenity_english_5.1_1536_small.eac3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("gen/eac3_51_192k.ec3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("gen/eac3_51_384k.ec3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("gen/eac3_51_640k.ec3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
    ("gen/eac3_71.mp4", Bar::Lossy { edge: 0 }, Gap("S7: no E-AC-3 decoder")),
    ("gen/eac3_71.mkv", Bar::Lossy { edge: 0 }, Gap("S7: no E-AC-3 decoder")),
    ("gen/eac3_71.ts", Bar::Lossy { edge: 0 }, Gap("S7: no E-AC-3 decoder")),
    ("gen/sync_51.ec3", Bar::Lossy { edge: 0 }, Gap("S7: no demuxer for a raw E-AC-3 file")),
];

/// Our decode of the first audio stream: interleaved bytes in the decoder's sample format, the
/// format, channels and sample rate.
fn decode(name: &str) -> Result<(Vec<u8>, SampleFormat, usize, u32), String> {
    let path = corpus_dir().join(name);
    let demux = ketkino_format::open(Arc::new(FileSource::open(&path).map_err(|e| e.to_string())?)).map_err(|e| format!("open: {e}"))?;
    let a = demux.info().streams.iter().position(|s| s.kind == StreamKind::Audio).ok_or("no audio stream")?;
    let mut r = ketkino_codec::StreamReader::with_policy(demux, a, HwPolicy::Auto).map_err(|e| format!("decoder: {e}"))?;
    let (mut raw, mut format, mut channels, mut rate) = (Vec::new(), SampleFormat::F32, 0, 0);
    while let Some(f) = r.next_frame().map_err(|e| format!("decode: {e}"))? {
        let Frame::Audio(a) = f else { continue };
        if !raw.is_empty() && a.format != format {
            return Err(format!("sample format changed from {format:?} to {:?}", a.format));
        }
        format = a.format;
        channels = a.layout.channels() as usize;
        rate = a.sample_rate;
        raw.extend_from_slice(&a.data);
    }
    Ok((raw, format, channels, rate))
}

/// ffmpeg's name for a sample format (raw output and `pcm_*` codec).
fn ffmpeg_name(f: SampleFormat) -> &'static str {
    match f {
        SampleFormat::U8 => "u8",
        SampleFormat::S16 => "s16le",
        SampleFormat::S24 => "s24le",
        SampleFormat::S32 => "s32le",
        SampleFormat::F32 => "f32le",
        SampleFormat::F64 => "f64le",
    }
}

/// One file against ffmpeg. `Ok` holds a one-line summary; `Err` says what failed.
fn check(name: &str, bar: Bar) -> Result<String, String> {
    let (ours, format, channels, rate) = decode(name)?;
    if ours.is_empty() || channels == 0 {
        return Err("no audio decoded".into());
    }
    // Lossless: compare in our output format, so "exact" means exact. Lossy decoders give f32.
    if matches!(bar, Bar::Lossy { .. } | Bar::Dithered { .. }) && format != SampleFormat::F32 {
        return Err(format!("a lossy decoder gave {format:?}, not f32"));
    }
    // AC-3 / E-AC-3: ours applies no dynamic range compression (cinema), so neither may ffmpeg.
    let opts: &[&str] =
        if [".ac3", ".ec3", ".eac3"].iter().any(|e| name.ends_with(e)) || name.contains("ac3_") || name.contains("eac3_") { &["-drc_scale", "0"] } else { &[] };
    let theirs = ffmpeg_rawaudio_with(&corpus_dir().join(name), opts, 0, ffmpeg_name(format))?;
    let frame = channels * format.bytes();
    let (n_ours, n_theirs) = (ours.len() / frame, theirs.len() / frame);
    if theirs.len() % frame != 0 {
        return Err(format!("{channels} channels here, but ffmpeg's output isn't a whole number of {channels}-channel frames"));
    }
    let lens = format!("{n_ours} vs ffmpeg {n_theirs} sample frames, {channels} ch, {rate} Hz");
    match bar {
        Bar::Exact => {
            if ours != theirs {
                let first = ours.iter().zip(&theirs).position(|(a, b)| a != b);
                return Err(format!("not bit-exact ({lens}, {format:?}, first difference at byte {first:?})"));
            }
            Ok(format!("bit-exact ({lens}, {format:?})"))
        }
        Bar::Lossy { edge } => {
            // The ends may differ by a partial codec frame (edit lists, padding).
            if n_ours.abs_diff(n_theirs) > 2048 {
                return Err(format!("length differs ({lens})"));
            }
            let n = n_ours.min(n_theirs);
            let cut = edge.min(n / 4);
            let (a, b) = (&ours[cut * frame..(n - cut) * frame], &theirs[cut * frame..(n - cut) * frame]);
            let db = snr_f32le(a, b);
            if db < LOSSY_DB {
                return Err(format!("SNR {db:.1} dB < {LOSSY_DB} ({lens})"));
            }
            Ok(format!("SNR {db:.1} dB ({lens})"))
        }
        Bar::Dithered { db: bar } => {
            if n_ours.abs_diff(n_theirs) > 2048 {
                return Err(format!("length differs ({lens})"));
            }
            let n = n_ours.min(n_theirs) * frame;
            let mse = ours[..n]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(theirs[..n].as_chunks::<4>().0)
                .map(|(a, b)| (f32::from_le_bytes(*a) as f64 - f32::from_le_bytes(*b) as f64).powi(2))
                .sum::<f64>()
                / (n / 4) as f64;
            let db = 10.0 * (0.5 / mse.max(1e-30)).log10();
            if db < bar {
                return Err(format!("difference {db:.1} dB below full scale < {bar} ({lens})"));
            }
            Ok(format!("difference {db:.1} dB below full scale ({lens})"))
        }
    }
}

/// The whole table, never failing: the S0 baseline and a progress report.
#[test]
#[ignore = "a report: run with --ignored --nocapture"]
fn survey() {
    require_tool!(Tool::Ffmpeg);
    let (mut ok, mut bad) = (0, 0);
    for &(name, bar, status) in FILES {
        if !corpus_dir().join(name).exists() {
            eprintln!("SKIP  {name}");
            continue;
        }
        let gap = match status {
            Works => String::new(),
            Gap(why) => format!("   [known gap, {why}]"),
        };
        match check(name, bar) {
            Ok(msg) => {
                ok += 1;
                eprintln!("ok    {name}: {msg}{gap}");
            }
            Err(msg) => {
                bad += 1;
                eprintln!("FAIL  {name}: {msg}{gap}");
            }
        }
    }
    eprintln!("{ok} ok, {bad} failing");
}

/// Every format marked `Works` decodes like ffmpeg.
#[test]
fn working_formats_match_ffmpeg() {
    require_tool!(Tool::Ffmpeg);
    let mut failed = Vec::new();
    for &(name, bar, _) in FILES.iter().filter(|f| matches!(f.2, Works)) {
        if !corpus_dir().join(name).exists() {
            eprintln!("SKIPPED: {name} not in the corpus (cargo xtask fetch-corpus)");
            continue;
        }
        match check(name, bar) {
            Ok(msg) => eprintln!("ok    {name}: {msg}"),
            Err(msg) => failed.push(format!("{name}: {msg}")),
        }
    }
    assert!(failed.is_empty(), "{} file(s) failed:\n{}", failed.len(), failed.join("\n"));
}

/// Every known gap still fails, so a fix can't go unnoticed: mark it `Works` when it lands.
#[test]
fn known_gaps_still_fail() {
    require_tool!(Tool::Ffmpeg);
    let mut fixed = Vec::new();
    for &(name, bar, status) in FILES {
        let Gap(why) = status else { continue };
        if corpus_dir().join(name).exists() && check(name, bar).is_ok() {
            fixed.push(format!("{name} ({why})"));
        }
    }
    assert!(fixed.is_empty(), "these now pass: mark them Works in FILES:\n{}", fixed.join("\n"));
}

/// Reads all of `data`'s first audio stream leniently (as KDCP does): sample frames and the
/// number concealed.
fn read_lenient(data: Vec<u8>) -> (u64, u64) {
    let demux = ketkino_format::open(Arc::new(ketkino_core::MemorySource(data))).unwrap();
    let a = demux.info().streams.iter().position(|s| s.kind == StreamKind::Audio).unwrap();
    let mut r = ketkino_codec::MediaReader::new(demux, &[a], ketkino_codec::DecoderOptions { hw: HwPolicy::Auto, gpu_surfaces: false }).unwrap();
    r.lenient = true;
    let mut samples = 0u64;
    while let Some(f) = r.next_frame(a).unwrap() {
        if let Frame::Audio(f) = f {
            samples += f.samples as u64;
        }
    }
    (samples, r.concealed_samples(a))
}

/// Phase 11 S1: damaged audio comes out as silence of the right length (so sound read without
/// timestamps keeps its sync) and is counted, so callers can warn.
#[test]
fn damaged_audio_is_concealed_and_counted() {
    for name in ["gen/aac_stereo.m4a", "gen/mp3_stereo.mp3"] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            eprintln!("SKIPPED: {name} not in the corpus");
            continue;
        }
        let good = std::fs::read(&path).unwrap();
        let (clean, none) = read_lenient(good.clone());
        assert_eq!(none, 0, "{name}: nothing to conceal in the clean file");
        let mut bad = good;
        let mid = bad.len() / 2;
        for b in &mut bad[mid..mid + 3000] {
            *b ^= 0x5A;
        }
        let (samples, concealed) = read_lenient(bad);
        eprintln!("{name}: {clean} samples clean, {samples} damaged, {concealed} concealed");
        assert!(concealed > 0, "{name}: the damage wasn't counted");
        assert!(samples.abs_diff(clean) <= 1152, "{name}: {samples} samples vs {clean} clean: sync lost");
    }
}

/// S2: WAVE_FORMAT_EXTENSIBLE speaker masks and the BWF time reference reach the stream info.
#[test]
fn wav_speaker_masks_and_bwf_time_reference() {
    for (name, mask) in [("gen/pcm_s24_71.wav", 0x63F), ("gen/sync_quad.wav", 0x33), ("gen/sync_50.wav", 0x37)] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            continue;
        }
        let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
        let a = demux.info().streams[0].audio.clone().unwrap();
        assert_eq!(a.channel_mask, Some(mask), "{name}");
    }
    let path = corpus_dir().join("gen/bwf_10h.wav");
    if path.exists() {
        let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
        let t = demux.info().metadata.iter().find(|(k, _)| k == "time_reference").map(|(_, v)| v.clone());
        assert_eq!(t.as_deref(), Some("1728000000"), "10:00:00 at 48 kHz");
    }
}

/// S2: an RF64 file over 4 GB (sparse, so it takes no disk space): its length comes from the
/// ds64 chunk, and the samples past 4 GB are read.
#[test]
fn rf64_over_4_gb() {
    use std::io::{Seek, SeekFrom, Write};
    let (channels, bytes) = (2u16, 3u16); // 24-bit stereo
    let block = (channels * bytes) as u64;
    let frames: u64 = (5u64 << 30) / block; // 5 GiB of samples
    let data_len = frames * block;
    let mut h = Vec::new();
    h.extend_from_slice(b"RF64");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    h.extend_from_slice(b"WAVEds64");
    h.extend_from_slice(&28u32.to_le_bytes());
    let riff = 4 + 36 + 24 + 8 + data_len;
    h.extend_from_slice(&riff.to_le_bytes());
    h.extend_from_slice(&data_len.to_le_bytes());
    h.extend_from_slice(&frames.to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes()); // table length
    h.extend_from_slice(b"fmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&(48_000 * block as u32).to_le_bytes());
    h.extend_from_slice(&(block as u16).to_le_bytes());
    h.extend_from_slice(&(bytes * 8).to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&u32::MAX.to_le_bytes());
    let path = std::env::temp_dir().join(format!("ketkino-rf64-{}.wav", std::process::id()));
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(&h).unwrap();
    // The last sample frame: a marker value in both channels; everything before it is a hole.
    let marker = [0x56u8, 0x34, 0x12];
    f.seek(SeekFrom::Start(h.len() as u64 + data_len - block)).unwrap();
    f.write_all(&[marker, marker].concat()).unwrap();
    drop(f);
    let result = std::panic::catch_unwind(|| {
        let mut demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
        let s = demux.info().streams[0].clone();
        assert_eq!(s.duration.unwrap().value as u64, frames, "length from ds64");
        let near_end = ketkino_core::Timestamp::new(frames as i64 - 48_000, s.time_base);
        demux.seek(0, near_end, ketkino_format::SeekMode::Keyframe).unwrap();
        let (mut last, mut packets) = (Vec::new(), 0);
        while let Some(p) = demux.read_packet().unwrap() {
            last = p.data;
            packets += 1;
        }
        let tail = &last[last.len().saturating_sub(6)..];
        assert!(tail == [marker, marker].concat(), "the last sample past 4 GB: {packets} packets, tail {tail:02x?}");
    });
    std::fs::remove_file(&path).unwrap();
    result.unwrap();
}

/// Our decode of `data`'s first audio stream: sample frames.
fn sample_frames(data: Vec<u8>) -> u64 {
    let demux = ketkino_format::open(Arc::new(ketkino_core::MemorySource(data))).unwrap();
    let mut r = ketkino_codec::StreamReader::new(demux, 0).unwrap();
    let mut n = 0;
    while let Some(Frame::Audio(a)) = r.next_frame().unwrap() {
        n += a.samples as u64;
    }
    n
}

/// S3: an MP3 ending in an APEv2 tag and an ID3v1 tag (as taggers leave them) keeps every frame:
/// the last frame used to be dropped because a tag, not a frame header, followed it.
#[test]
fn mp3_tags_at_the_end_cost_no_audio() {
    let path = corpus_dir().join("gen/sync_stereo.mp3");
    if !path.exists() {
        return;
    }
    let clean = std::fs::read(&path).unwrap();
    let want = sample_frames(clean.clone());
    // APEv2: header, one item (Title = KDCP), footer; then a 128-byte ID3v1 tag.
    let item = [&5u32.to_le_bytes()[..], &0u32.to_le_bytes(), b"Title\0", b"KDCP"].concat();
    let tag_size = (item.len() + 32) as u32;
    let ape = |flags: u32| [&b"APETAGEX"[..], &2000u32.to_le_bytes(), &tag_size.to_le_bytes(), &1u32.to_le_bytes(), &flags.to_le_bytes(), &[0u8; 8]].concat();
    let mut tagged = clean;
    tagged.extend(ape(0xA000_0000)); // header: has a header, this is the header
    tagged.extend(&item);
    tagged.extend(ape(0x8000_0000)); // footer: has a header
    let mut v1 = vec![0u8; 128];
    v1[..3].copy_from_slice(b"TAG");
    v1[3..7].copy_from_slice(b"KDCP");
    tagged.extend(v1);
    assert_eq!(sample_frames(tagged), want, "samples lost to the tags at the end");
}

/// S3: free-format MP3 (no bit rate in the header; LAME `--freeformat`). ffmpeg can't decode it
/// ("Header missing"), so mpg123 is the reference here.
#[test]
fn free_format_mp3_matches_mpg123() {
    let name = "gen/mp3_free_format.mp3";
    let path = corpus_dir().join(name);
    let mpg123 = ["/opt/homebrew/bin/mpg123", "/usr/local/bin/mpg123"].into_iter().map(std::path::PathBuf::from).find(|p| p.is_file());
    let (true, Some(mpg123)) = (path.exists(), mpg123) else {
        eprintln!("SKIPPED: {name} or mpg123 missing");
        return;
    };
    let out = std::process::Command::new(mpg123).args(["-q", "-e", "f32", "-s"]).arg(&path).output().unwrap();
    assert!(out.status.success());
    let (ours, format, channels, rate) = decode(name).unwrap();
    assert_eq!((format, channels, rate), (SampleFormat::F32, 2, 44_100));
    let frame = channels * 4;
    let (n_ours, n_theirs) = (ours.len() / frame, out.stdout.len() / frame);
    eprintln!("{name}: {n_ours} vs mpg123 {n_theirs} sample frames");
    assert!(n_ours.abs_diff(n_theirs) <= 1152, "length");
    let n = n_ours.min(n_theirs);
    let edge = 2 * 1152;
    let db = snr_f32le(&ours[edge * frame..(n - edge) * frame], &out.stdout[edge * frame..(n - edge) * frame]);
    eprintln!("{name}: SNR {db:.1} dB vs mpg123");
    assert!(db >= LOSSY_DB, "SNR {db:.1} dB");
}

/// Every audio frame of the first audio stream after `seek` (or from the start): its first sample's
/// index (from its time) and its interleaved `f32` samples (bytes).
fn f32_frames(name: &str, seek: Option<f64>) -> (Vec<(i64, Vec<u8>)>, usize) {
    let path = corpus_dir().join(name);
    let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    let a = demux.info().streams.iter().position(|s| s.kind == StreamKind::Audio).unwrap();
    let mut r = ketkino_codec::StreamReader::with_policy(demux, a, HwPolicy::Auto).unwrap();
    if let Some(t) = seek {
        r.seek(ketkino_core::Timestamp::new((t * 1000.0) as i64, ketkino_core::Rational::new(1, 1000))).unwrap();
    }
    let (mut out, mut channels) = (Vec::new(), 0);
    while let Some(f) = r.next_frame().unwrap() {
        let Frame::Audio(a) = f else { continue };
        assert_eq!(a.format, SampleFormat::F32);
        channels = a.layout.channels() as usize;
        let at = (a.pts.unwrap().seconds() * a.sample_rate as f64).round() as i64;
        out.push((at, a.data));
    }
    (out, channels)
}

#[test]
fn aac_seeks_pre_roll() {
    for name in ["gen/aac_44k.m4a", "gen/heaac_v1_stereo.m4a", "gen/sync_51_aac.m4a", "gen/aac_adts.aac", "gen/heaac_v1_adts.aac"] {
        if !corpus_dir().join(name).exists() {
            eprintln!("skip {name}: not in the corpus");
            continue;
        }
        let (all, ch) = f32_frames(name, None);
        let whole: Vec<u8> = all.iter().flat_map(|f| f.1.iter().copied()).collect();
        let first = all[0].0;
        let (after, _) = f32_frames(name, Some(1.0));
        let (at, ref samples) = after[0];
        let from = ((at - first) as usize) * ch * 4;
        let reference = &whole[from..from + samples.len()];
        let db = snr_f32le(reference, samples);
        eprintln!("{name}: after a seek to 1 s, the frame at sample {at}: {db:.1} dB against a straight decode");
        assert!(db >= LOSSY_DB, "{name}: {db:.1} dB after a seek");
    }
}

/// S4: two hours of AAC through our encoder (AudioToolbox on macOS), MP4 and decoder keep their
/// length and their sync to the sample: a 1 kHz beep every 10 minutes is found at the same offset
/// from where it was put each time. Slow (about a minute): run with `--ignored`.
#[test]
#[ignore = "slow: two hours of audio"]
fn aac_two_hours_no_drift() {
    use ketkino_codec::{AudioSpec, EncoderSettings, RateControl, StreamSpec, open_encoder};
    use ketkino_core::{AudioFrame, ChannelLayout, CodecId, Rational, Timestamp};
    const RATE: usize = 48_000;
    const SECONDS: usize = 7200;
    let beeps: Vec<usize> = (0..12).map(|k| (k * 600 + 1) * RATE).chain([7199 * RATE]).collect();
    let sample = |n: usize| -> f32 {
        let t = n as f32 / RATE as f32;
        let beep = beeps.iter().any(|&b| n >= b && n < b + RATE / 100);
        if beep { 0.8 * (2.0 * std::f32::consts::PI * 1000.0 * t).sin() } else { 0.0 }
    };
    let path = std::env::temp_dir().join(format!("ketkino-2h-{}.m4a", std::process::id()));
    let spec = StreamSpec::Audio(AudioSpec { sample_rate: RATE as u32, channels: 1 });
    let mut enc = open_encoder(&CodecId::Aac, &spec, &EncoderSettings { rate: RateControl::Cbr { kbps: 64 }, ..Default::default() }).unwrap();
    let mut mux = ketkino_format::create_muxer(&path, ketkino_format::ContainerKind::Mp4, Default::default()).unwrap();
    let mut packets = Vec::new();
    for second in 0..SECONDS {
        let data: Vec<u8> = (second * RATE..(second + 1) * RATE).flat_map(|n| sample(n).to_le_bytes()).collect();
        let f = AudioFrame {
            format: SampleFormat::F32,
            layout: ChannelLayout::Mono,
            sample_rate: RATE as u32,
            samples: RATE,
            pts: Some(Timestamp::new((second * RATE) as i64, Rational::new(1, RATE as i64))),
            data,
        };
        enc.send(Some(&Frame::Audio(f))).unwrap();
        while let Some(p) = enc.receive().unwrap() {
            packets.push(p);
        }
    }
    enc.send(None).unwrap();
    while let Some(p) = enc.receive().unwrap() {
        packets.push(p);
    }
    let params = enc.params();
    let s = mux.add_stream(&params).unwrap();
    for mut p in packets {
        p.stream = s;
        mux.write_packet(&p).unwrap();
    }
    mux.set_duration(s, params.info.duration.unwrap()).unwrap();
    mux.finish().unwrap();

    let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
    let mut r = ketkino_codec::StreamReader::with_policy(demux, 0, HwPolicy::Auto).unwrap();
    let mut decoded: Vec<f32> = Vec::with_capacity(SECONDS * RATE);
    while let Some(f) = r.next_frame().unwrap() {
        let Frame::Audio(a) = f else { continue };
        decoded.extend(a.data.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)));
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(decoded.len(), SECONDS * RATE, "length");
    // Each beep's place: the lag (within 2 ms) at which the decoded sound best matches the beep
    // as it was put.
    let offsets: Vec<f64> = beeps
        .iter()
        .map(|&b| {
            let beep: Vec<f32> = (b..b + RATE / 100).map(sample).collect();
            let corr = |lag: i64| -> f64 { beep.iter().enumerate().map(|(i, &x)| x as f64 * decoded[(b as i64 + lag) as usize + i] as f64).sum() };
            (-96..=96i64).max_by(|&a, &c| corr(a).total_cmp(&corr(c))).unwrap() as f64
        })
        .collect();
    eprintln!("beep lags against where they were put, every 10 min over 2 h: {offsets:.2?} samples");
    assert!(offsets.iter().all(|&o| (o - offsets[0]).abs() <= 1.0 && o.abs() <= 48.0), "drift: {offsets:?}");
}

/// S6: AC-3 streams say what they are: the speaker layout of every `acmod` (as FFmpeg names it),
/// the dialogue level and Lt/Rt matrix surround, in raw files and in MP4.
#[test]
fn ac3_streams_describe_themselves() {
    for (name, channels, mask, dialnorm, ltrt) in [
        ("gen/ac3_mono.ac3", 1, 0x4, -31, false),
        ("gen/ac3_ltrt_dialnorm27.ac3", 2, 0x3, -27, true),
        ("gen/ac3_21.ac3", 3, 0xb, -31, false),
        ("gen/ac3_30.ac3", 3, 0x7, -31, false),
        ("gen/ac3_quad.ac3", 4, 0x603, -31, false),
        ("gen/ac3_51.ac3", 6, 0x60f, -31, false),
        ("gen/ac3_51.mp4", 6, 0x60f, -31, false),
        ("gen/eac3_51_384k.ec3", 6, 0x60f, -31, false),
        ("fate/eac3/the_great_wall_7.1.eac3", 8, 0x63f, -31, false),
        ("gen/eac3_71.mp4", 8, 0x63f, -31, false),
    ] {
        let path = corpus_dir().join(name);
        if !path.exists() {
            eprintln!("skip {name}: not in the corpus");
            continue;
        }
        let demux = ketkino_format::open(Arc::new(FileSource::open(&path).unwrap())).unwrap();
        let a = demux.info().streams[0].audio.clone().unwrap();
        let info = a.ac3.unwrap_or_else(|| panic!("{name}: no AC-3 info"));
        eprintln!("{name}: {} ch, mask {:?}, {info:?}", a.channels, a.channel_mask.map(|m| format!("{m:#x}")));
        assert_eq!((a.channels, a.channel_mask), (channels, Some(mask)), "{name}");
        if !info.enhanced {
            assert_eq!((info.dialnorm_db, info.matrix_surround, info.dual_mono), (dialnorm, ltrt, false), "{name}");
        }
    }
}
