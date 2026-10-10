# Third-party attribution

## FilmCraft (MIT OR Apache-2.0, used under MIT)
<https://github.com/storytold/filmcraft>. Copyright (c) the FilmCraft / ArtCraft authors.

KDCP's design-token approach (`crates/kdcp-ui/src/theme.rs`) follows FilmCraft's
`crates/ui-egui/src/theme.rs`. The layout metrics and neutral grey text values are taken from
it. The accent and background colours are KDCP's own brand palette. "ArtCraft" and
"FilmCraft" names and logos are trademarks of their owners and are not used by KDCP.

## asdcplib (BSD 3-Clause style licence)
<https://github.com/cinecert/asdcplib>. Copyright (c) 2003-2012, John Hurst. All rights reserved.

`crates/kdcp-mxf` follows asdcplib's behaviour. Two parts re-implement logic or data read from
its source:
- **Encryption (`crypto.rs`):** the ST 429-6 details (check value, padding, FIPS 186-2 MIC key
  derivation, integrity pack), from `AS_DCP_AES.cpp`, `KM_prng.cpp` and `h__Writer.cpp`.
- **MCA label table (`mca.rs`):** channel symbols, names and dictionary labels, from `MDD.cpp`
  and `MXF.cpp`.

Its licence, verbatim from asdcplib `COPYING`:

```text
AS-DCP Lib is Copyright (c) 2003-2012, John Hurst
All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.
3. The name of the author may not be used to endorse or promote products
   derived from this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS OR
IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES
OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED.
IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR ANY DIRECT, INDIRECT,
INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT
NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF
THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
```

## Liberation Sans 2.1.5 (SIL Open Font License 1.1)
`assets/fonts/LiberationSans-{Regular,Bold,Italic,BoldItalic}.ttf`, from
https://github.com/liberationfonts/liberation-fonts (release 2.1.5). Used as the default
subtitle font: embedded in SMPTE timed-text MXFs and used for burn-in. Copyright (c) 2010
Google Corporation (Reserved Font Arimo, Tinos and Cousine), Copyright (c) 2012 Red Hat, Inc.
(Reserved Font Name Liberation). The full licence is in
`assets/fonts/LiberationSans-LICENSE.txt`.

## Inter 4.1 and JetBrains Mono 2.304 (SIL Open Font License 1.1)
`assets/fonts/Inter-{Regular,SemiBold}.ttf` (https://github.com/rsms/inter, Copyright (c) 2016
The Inter Project Authors) and `assets/fonts/JetBrainsMono-Regular.ttf`
(https://github.com/JetBrains/JetBrainsMono, Copyright 2020 The JetBrains Mono Project
Authors). The UI fonts. Licences: `assets/fonts/Inter-LICENSE.txt`,
`assets/fonts/JetBrainsMono-LICENSE.txt`.

## Ketkino (MIT)
The media engine in `../ketkino`, compiled into the KDCP binary: demuxing, decoding, encoding and
muxing of video and audio. Its own notices are in `Ketkino-MIT.txt` and
`Ketkino-ATTRIBUTION.md`; the FilmCraft codec and container crates it vendors are MIT
(`FilmCraft-MIT.txt`). No FFmpeg code is used or shipped.

## Planned bundled components (added when they land)
- OpenJPEG (BSD 2-Clause)
