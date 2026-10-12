# Ketkino pipeline (K5)

How a transcode runs, what the presets and filters are, and what was measured. The numbers come
from the M1 (8 cores, one media engine); see `crates/ketkino-pipeline/tests/acceptance.rs`.

## The command line

```
ketkino transcode IN OUT [--preset NAME|FILE.toml] [options]    one file
ketkino batch --out DIR --preset A [--preset B] [--jobs N] IN...  every input with every preset
ketkino watch DIR --out DIR --preset A [--settle SECONDS]        files that appear in DIR
ketkino presets [--dir DIR] [--show NAME]                        list, or print one as TOML
```

`transcode` options change what the preset says: `--vcodec --acodec --crf --bitrate --vbr
--profile --speed --gop --bframes --software --size --fit --fps --max-fps --frames --crop --pad
--deinterlace [field] --tonemap --burnin TEXT --hdr --ar --ac --gain --loudnorm [LUFS]
--faststart --resume [SECONDS]`. Ctrl-C cancels cleanly (the half-written output is removed; with
`--resume` the finished pieces stay and the same command continues).

## How a job runs

```
                       ┌─ video stage ─ filters → frame rate → convert → encoder ─┐
 demux → decode thread ┤                                                          ├→ writer → file
                       └─ audio stage ─ align → filters → convert → encoder ──────┘
```

- Every arrow is a bounded queue (`Limits`: 4 pictures, 16 audio frames, 32 packets). A slow
  stage makes the one before it wait, so memory is a few pictures, not the file.
- The decode thread feeds the lane that is furthest behind in time, so picture and sound never
  drift apart in the queues.
- The writer releases a packet once no running lane can still produce an earlier one, so the
  file is interleaved by decode time whatever the encoders' delays.
- `transcode_multi` runs several outputs from one decode (4K HEVC → ProRes 4K and H.264 1080p):
  each output has its own stages and file; the decode thread hands each picture to all of them.
- Sound that starts later than the first picture gets silence in front; sound that starts earlier
  is cut. Both streams then start together.
- The start timecode is kept (a timecode track, or the video's own) and re-expressed in the
  output frame rate (the time of day stays the same; 29.97 drop-frame in and out is handled).
- After a failure or a cancel the half-written output is deleted.

## Resumable encodes

`--resume SECONDS` (or `resume_segment_seconds` in a preset) cuts the **video** into segments.
Each segment is encoded on its own by a fresh encoder (so it starts on a key frame) and written
to `OUT.ketkino-parts/video-NNNNN.part`; the sound is encoded in one piece first
(`audio.part`). When everything is there the pieces are joined with the muxer, without
encoding again, and the folder is removed. A part is written under a temporary name and renamed
when complete, so a crash never leaves a half part that looks finished. A manifest holds a
fingerprint of the input (path, size, modification time) and of the job; parts of another job or
another version of the file are discarded.

What it costs: rate control starts again in each segment (a small seam in bitrate; none for
ProRes, which codes every picture alone: a resumed ProRes file is byte-identical to a one-pass
one, and that is a test), and each segment seeks to the key frame before its start and decodes
forward.

## Filters (`ketkino-filter`)

| Step | What it does |
|---|---|
| `crop`, `pad`, `scale`, `--fit letterbox|fill` | Byte copies per plane, so any pixel format works (also NV12/P010). Pixel aspect ratio is respected by `fit`. |
| frame rate | Each output picture shows the source picture on screen at its centre: drop or repeat. `--max-fps` divides by the smallest whole number that gets under the ceiling. No blending yet. |
| `deinterlace` | Temporal and spatial interpolation of the yadif class, written from the idea, not from any code: keep one field, rebuild the other along edges, limited by what the fields before and after allow. `frame` (one picture per frame) or `field` (double rate). |
| `tonemap` | PQ or HLG to BT.709 SDR: linear light with 203 cd/m² as reference white, BT.2020 to BT.709 primaries, a soft shoulder on luminance (colours keep their ratios), BT.709 transfer. Output is tagged BT.709. |
| `burnin` | 5×7 bitmap text, white on a dark box; `{tc}`, `{frame}`, `{time}`. |
| audio `resample` | Streaming windowed sinc (Blackman-Harris, 16 zero crossings each side), polyphase tables for the rational ratio. |
| audio `remix` | Mono, stereo, 5.1, 7.1 with BS.775 coefficients, normalised so a full-scale input can't clip; the LFE is dropped when mixing down. |
| audio `loudnorm` | The audio is measured first (BS.1770-4 K-weighting, EBU R128 gating), then one constant gain is applied, limited so the true peak (4× oversampled) stays under the ceiling. Not the dynamic filter of the same name in other tools. |

## Presets

TOML, one file each (`ketkino presets --show NAME` prints one). Unknown keys are errors, so a typo
doesn't silently do nothing. Built in: `h264-1080p-web`, `h264-720p-web`,
`h264-1080p-sdr-from-hdr`, `hevc-4k-hdr`, `prores-422hq-master`, `prores-proxy`, `dnxhr-hqx`,
`broadcast-r128`, `review-burnin`, `png-sequence`.

```toml
name = "my-preset"
extension = "mp4"
faststart = true
resume_segment_seconds = 120      # optional

[video]
codec = "h264"                    # h264 hevc prores dnxhr png tiff dpx
crf = 20.0                        # or bitrate_kbps [+ max_bitrate_kbps for VBR]
size = [1920, 1080]
fit = "letterbox"                 # stretch (default) letterbox fill
max_fps = 30

[[video.filter]]
type = "deinterlace"              # crop pad scale deinterlace tonemap burnin

[audio]
codec = "aac"                     # aac pcm16 pcm24 pcm32 pcmf32
channels = 2
sample_rate = 48000

[[audio.filter]]
type = "loudnorm"
target_lufs = -23.0
```

## Batch queue

`Batch::add(input, output, job)`, `add_preset`, `add_matrix(inputs, presets, dir)`, then
`info/list/cancel/cancel_all/pause/wait_idle` and `on_event` (queued, started, finished). Jobs
start in order when the budget allows: each has a cost (cores: all of them for a software
encoder, a quarter for a hardware one; hardware encoder sessions; memory from the frame size)
and the running jobs' costs must fit `BatchConfig` (default: all cores, 2 hardware sessions,
4 GB, 4 jobs). The first job always runs, so one bigger than the budget still goes, alone.
`WatchFolder` polls a folder and queues files that have kept the same size and modification time
for `settle` (default 3 s); it queues each file once.

## Measured (M1, release build, `acceptance.rs`)

Source: synthetic 4K 24 fps HEVC (VideoToolbox, 12 Mbit/s) with stereo PCM and timecode
01:00:00:00. Outputs: ProRes 422 HQ 3840×2160 with PCM, and H.264 1080p (VideoToolbox 8 Mbit/s)
with AAC, **from one decode**.

| Source length | Frames | Time | Speed | Resident memory, first half / second half of the run |
|---|---|---|---|---|
| 10 s | 240 | 14.9 s | 16.1 fps | 1140 / 1131 MB |
| 40 s | 960 | 58.2 s | 16.5 fps | 1237 / 1181 MB |

- Memory does not grow with length (4× the frames, no more memory). About 1.1 GB is the
  decoder's reference pictures, the queues, two encoders and the test's own copy of the source.
- Picture and sound durations equal the source's within 10 ms (picture) and 30 ms (sound);
  timecode is 01:00:00:00 in both files.
- Cancel at 50% and resume (20 s source, 4 s segments, ProRes 4K): 2 segments reused, 3 encoded;
  the result has all 480 frames, the same duration and timecode.
- The speed is the software ProRes 4K encoder's (the H.264 side is on the media engine). At
  16 fps a 2-hour source would take about 3 hours. **A 2-hour source was not run**; memory was
  measured at two lengths instead and is flat.
