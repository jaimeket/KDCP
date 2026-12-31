# Changelog

## 1.1.0 (31 December 2026)

The first release on GitHub.

### Bit rate and quality

- Quality presets (Standard, High, Maximum). Standard matches easyDCP's file size on real
  footage and is faster than it at both 2K and 4K.
- A 250 Mbit/s ceiling by default, and an opt-in up to 500.
- **A real conformance bug fixed:** `dcpverify` rejected frames where one colour component held
  most of the data. The encoder now enforces the DCI per-component limit.
- `kdcp qc --limit-mbps`; `kdcp make` prints the mean and peak bit rate.
- Competitive features: JPEG2000 copy modes, `kdcp merge`, subtitle fades and the `kdcp subs`
  converter, server compatibility switches, and trimmed track files.

### Immersive audio packaging

- **Immersive audio (IAB):** `kdcp set <project> immersive_audio=<track.mxf> audio.channels=16`
  puts a finished, unencrypted IAB track file (SMPTE ST 429-18) in the DCP next to its 5.1 or 7.1
  sound, with the sync signal on channel 14 and its own key in KDMs. KDCP doesn't make or play the
  immersive mix. Tested with synthetic tracks only; try the DCP on a real processor first.

### Parity with easyDCP Creator+

- **IMF output** ([details](src/docs/features.md#imf-output)). Netflix Photon 5.0.1 reports no errors on the test
  packages, and asdcplib unwraps every track file to exactly the essence that went in.
- **Lossless, 12-bit and 4:2:2 JPEG2000** in our own encoder, for IMF. Lossless frames decode
  bit-exact in OpenJPEG. A DCP can't use them.
- **Visual weighting:** `dcp.visual_weighting=cinema`, or a distance in picture heights. On a
  grainy scan at 25–100 Mbit/s it gained 0.1–0.9 VMAF; clean footage and animation showed no
  difference.
- **Sign language video** (ISDCF Document 13): `kdcp set <project> sign_language=<file.webm>`, then
  `sign_language.language=<tag>`, with `audio.channels=16`.
  - The file is checked first: VP9, 480×640, 24 fps, 1 Mbit/s, a key frame every 2 seconds. An
    error comes with an `ffmpeg` command that makes a suitable one.
  - The Player shows the signer over the picture, trims keep it in sync, and its KDMs keep
    forensic marks out of the channel.

### Picture preparation on the GPU

- Resize, colour conversion and the wavelet transform run on the Mac's GPU: **real makes are
  41–69% faster at 2K and 52–66% at 4K** (M1). The rest of the encoder stays on the CPU.
- The picture is the same to within 0.005 dB, not byte for byte.
- On by default when a short test finds the GPU faster. Preferences › Front end, or
  `KDCP_J2K_FRONTEND=cpu`, turns it off. Fades, burnt-in subtitles and IMFs use the CPU.
- Makes, exports, examining, the Player and the Editor's preview now stop themselves when the computer is
  running out of memory. If one can't stop, KDCP closes; while the Editor is on screen, unsaved
  changes are first copied to a `Recovered` folder in the project.
- **Fixed:** a subtitle that crosses a reel edge no longer fades at the join or leaves a piece under
  15 frames, and reels without subtitles no longer cause warnings in ClairMeta and dcpverify.
- **Fixed:** in some H.264 and HEVC files, a make that started part-way in could use the wrong
  frames, or fill the computer's memory. Remake DCPs made from trimmed files of these kinds if
  their picture or sync looks off.

### Encoder speed

- Our own Lanczos3 resize, and a faster colour conversion: **real makes +11% (2K) and +10%
  (4K)**.
- λ estimates for High and Maximum (+3–9%), and a tuned Standard early stop (+9%, same size).
- GPU entropy coding (Tier-1) was measured again on the M1 and kept off: the serial MQ coder alone takes
  longer on the GPU than the whole Tier-1 stage does on the CPU.

### Every common sound format

- **MP3:**
  - Trimmed MP3 sources used to give silent DCP sound. MP3 now decodes through nanomp3,
    matching ffmpeg at 128 dB.
  - Exact trims, free-format files, MPEG-2/2.5 and mono.
- **AAC, HE-AAC v1/v2, ALAC and E-AC-3** decode through Apple's AudioToolbox.
  - **New readers:** raw `.aac` (ADTS), CAF, and raw AC-3/E-AC-3.
  - **AudioToolbox's undocumented quirks are handled:** E-AC-3 start-up samples, its remixing
    of 2.1/quad/5.0 layouts, and E-AC-3 7.1 packets.
- **AC-3 for cinema:** no dynamic-range compression, dialnorm shown, Lt/Rt flagged, and 1+1
  handled.
- **Never a silent track:** undecodable sound stops the make with the reason; damaged sound is
  concealed and reported; silent sound gets a warning.
- **Layouts:** mapping by speaker layout (WAVE channel masks, quad, 5.0 back, 7.1), and the BWF
  time reference.
- **Codec, profile, layout and notes** shown in `kdcp add`, `kdcp info` and the Audio tab.
- **7.1 fixes:**
  - The MCA labels and `MainSoundConfiguration` now put Lrs/Rrs on ST 428-12 channels 11/12,
    where the sound is. Before, they named 9/10, and none of ClairMeta, `dcpverify` or our
    verifier noticed; `kdcp verify` now checks this.
  - The ISDCF audio field follows the mapping.
  - The Player plays the back pair on multichannel devices.
