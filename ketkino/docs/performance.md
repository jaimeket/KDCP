# Ketkino performance

Written by `cargo xtask bench`. Don't edit by hand.

- Decoder: `ffmpeg version 9.0.2 Copyright (c) 2000-2026 the FFmpeg developers`, all threads, output discarded (`-f null`); best of 3 runs, wall clock
- Each run includes process start-up (about 50 ms), so short clips read a little low

| File | Frames | Seconds | FFmpeg fps |
|---|---|---|---|
| gen/h264_1080p.mp4 | 120 | 0.266 | 450.9 |
| gen/h264_2160p.mov | 48 | 1.384 | 34.7 |
| gen/hevc_1080p.mp4 | 120 | 0.294 | 407.7 |
| gen/hevc_2160p_main10.mp4 | 48 | 0.749 | 64.1 |
| gen/prores_hq_1080p.mov | 96 | 0.575 | 167.0 |
| gen/dnxhr_hq_1080p.mxf | 72 | 0.093 | 774.4 |
| gen/mpeg2_1080i.ts | 100 | 0.094 | 1069.3 |
| gen/vp9_1080p.webm | 72 | 0.158 | 455.3 |
