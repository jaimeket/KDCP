# Ketkino performance

Written by `cargo xtask bench`. Don't edit by hand.

- Decoder: `ffmpeg version 9.0.2 Copyright (c) 2000-2026 the FFmpeg developers`, all threads, output discarded (`-f null`); best of 5 runs, wall clock
- Ketkino: `ketkino decode` (release build, software decoders, all cores), wall time of the whole process, output discarded
- Each run includes process start-up, so short clips read a little low; `n/a` means Ketkino has no decoder for the stream

| File | Frames | FFmpeg fps | Ketkino fps | Ketkino / FFmpeg |
|---|---|---|---|---|
| gen/h264_1080p.mp4 | 120 | 485.2 | 335.5 | 0.69 |
| gen/h264_2160p.mov | 48 | 35.2 | 34.3 | 0.97 |
| gen/hevc_1080p.mp4 | 120 | 406.6 | 241.2 | 0.59 |
| gen/hevc_2160p_main10.mp4 | 48 | 65.3 | 69.9 | 1.07 |
| gen/prores_hq_1080p.mov | 96 | 174.3 | 178.0 | 1.02 |
| gen/dnxhr_hq_1080p.mxf | 72 | 780.3 | 302.2 | 0.39 |
| gen/mpeg2_1080i.ts | 100 | 1067.9 | 651.6 | 0.61 |
| gen/vp9_1080p.webm | 72 | 457.3 | 193.6 | 0.42 |
