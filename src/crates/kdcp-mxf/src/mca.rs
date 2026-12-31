//! Multichannel Audio labels (SMPTE ST 377-4, ST 429-2 Annex A) for Bv2.1 sound track files.

use crate::ul::Ul;

/// A DCP audio channel label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum McaChannel {
    L,
    R,
    C,
    Lfe,
    Ls,
    Rs,
    Lss,
    Rss,
    Lrs,
    Rrs,
    Hi,
    Vin,
    /// Sign language video data, not sound (ISDCF Document 13).
    Slvs,
    /// Sync signal of immersive audio, not sound (ST 430-12).
    FskSync,
}

impl McaChannel {
    /// `(symbol, name, dictionary label)` as asdcplib defines them.
    fn traits(self) -> (&'static str, &'static str, u8) {
        match self {
            McaChannel::L => ("L", "Left", 0x01),
            McaChannel::R => ("R", "Right", 0x02),
            McaChannel::C => ("C", "Center", 0x03),
            McaChannel::Lfe => ("LFE", "LFE", 0x04),
            McaChannel::Ls => ("Ls", "Left Surround", 0x05),
            McaChannel::Rs => ("Rs", "Right Surround", 0x06),
            McaChannel::Lss => ("Lss", "Left Side Surround", 0x07),
            McaChannel::Rss => ("Rss", "Right Side Surround", 0x08),
            McaChannel::Lrs => ("Lrs", "Left Rear Surround", 0x09),
            McaChannel::Rrs => ("Rrs", "Right Rear Surround", 0x0a),
            McaChannel::Hi => ("HI", "Hearing Impaired", 0x0e),
            McaChannel::Vin => ("VIN", "Visually Impaired-Narrative", 0x0f),
            McaChannel::Slvs => ("SLVS", "Sign Language Video Stream", 0),
            McaChannel::FskSync => ("FSKSync", "FSK Sync", 0x10),
        }
    }

    pub fn symbol(self) -> &'static str {
        self.traits().0
    }

    pub fn name(self) -> &'static str {
        self.traits().1
    }

    /// The MCA tag symbol: `ch<symbol>`, but plain `SLVS` and `FSKSync` for the data channels.
    pub fn tag_symbol(self) -> String {
        match self {
            McaChannel::Slvs | McaChannel::FskSync => self.symbol().into(),
            _ => format!("ch{}", self.symbol()),
        }
    }

    pub fn dictionary_id(self) -> Ul {
        if self == McaChannel::Slvs {
            return [
                0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x0d, 0x0d, 0x0f, 0x03, 0x02, 0x01, 0x01,
                0, 0,
            ];
        }
        let mut ul = [
            0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x0d, 0x03, 0x02, 0x01, 0, 0, 0, 0, 0,
        ];
        ul[11] = self.traits().2;
        ul
    }
}

/// The soundfield group the channels belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Soundfield {
    /// `sg51`, "5.1"
    FiveOne,
    /// `sg71`, "7.1DS"
    SevenOneDs,
}

impl Soundfield {
    pub fn symbol(self) -> &'static str {
        match self {
            Soundfield::FiveOne => "51",
            Soundfield::SevenOneDs => "71",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Soundfield::FiveOne => "5.1",
            Soundfield::SevenOneDs => "7.1DS",
        }
    }

    pub fn dictionary_id(self) -> Ul {
        let last = match self {
            Soundfield::FiveOne => 0x01,
            Soundfield::SevenOneDs => 0x02,
        };
        [
            0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x0d, 0x03, 0x02, 0x02, last, 0, 0, 0, 0,
        ]
    }

    /// The standard channel layout (MXF channel order) for this soundfield, at the SMPTE
    /// ST 428-12 positions: in 7.1DS the rear surrounds are channels 11 and 12, after two unused
    /// ones, which is where the sound pass writes them.
    pub fn channels(self) -> Vec<Option<McaChannel>> {
        use McaChannel::*;
        match self {
            Soundfield::FiveOne => [L, R, C, Lfe, Ls, Rs].map(Some).to_vec(),
            Soundfield::SevenOneDs => vec![
                Some(L),
                Some(R),
                Some(C),
                Some(Lfe),
                Some(Lss),
                Some(Rss),
                Some(Hi),
                Some(Vin),
                None,
                None,
                Some(Lrs),
                Some(Rrs),
            ],
        }
    }

    /// CPL `MainSoundConfiguration` text, e.g. `51/L,R,C,LFE,Ls,Rs`.
    pub fn cpl_configuration(self, channels: &[Option<McaChannel>]) -> String {
        let list: Vec<&str> = channels
            .iter()
            .map(|c| c.map_or("-", McaChannel::symbol))
            .collect();
        format!("{}/{}", self.symbol(), list.join(","))
    }
}

/// MCA labelling for a sound track file: one optional label per MXF channel, in order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mca {
    pub soundfield: Soundfield,
    /// Label for each channel in the file; `None` for unused channels.
    pub channels: Vec<Option<McaChannel>>,
    /// RFC 5646 spoken language, e.g. `en-US`.
    pub language: String,
}

impl Mca {
    /// The usual layout: e.g. 5.1 in a 6-channel file, or 5.1 + HI/VI in 8 channels.
    pub fn standard(soundfield: Soundfield, channel_count: usize, language: &str) -> Self {
        let mut channels = soundfield.channels();
        if soundfield == Soundfield::FiveOne && channel_count >= 8 {
            channels.extend([Some(McaChannel::Hi), Some(McaChannel::Vin)]);
        }
        channels.resize(channel_count, None);
        Mca {
            soundfield,
            channels,
            language: language.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_ids_match_asdcplib() {
        // From asdcp-wrap -m "51(L,R,C,LFE,Ls,Rs)" output.
        assert_eq!(
            McaChannel::L.dictionary_id()[8..12],
            [0x03, 0x02, 0x01, 0x01]
        );
        assert_eq!(
            McaChannel::Rs.dictionary_id()[8..12],
            [0x03, 0x02, 0x01, 0x06]
        );
        assert_eq!(
            Soundfield::FiveOne.dictionary_id()[8..12],
            [0x03, 0x02, 0x02, 0x01]
        );
    }

    #[test]
    fn standard_layouts_and_cpl_text() {
        let m = Mca::standard(Soundfield::FiveOne, 8, "en-US");
        assert_eq!(m.channels.len(), 8);
        assert_eq!(
            m.soundfield.cpl_configuration(&m.channels),
            "51/L,R,C,LFE,Ls,Rs,HI,VIN"
        );
        let m = Mca::standard(Soundfield::FiveOne, 16, "en");
        assert_eq!(
            m.soundfield.cpl_configuration(&m.channels[..9]),
            "51/L,R,C,LFE,Ls,Rs,HI,VIN,-"
        );
        // The rear surrounds sit at ST 428-12 channels 11 and 12, where the sound is written.
        let m = Mca::standard(Soundfield::SevenOneDs, 16, "en");
        assert_eq!(
            m.soundfield.cpl_configuration(&m.channels),
            "71/L,R,C,LFE,Lss,Rss,HI,VIN,-,-,Lrs,Rrs,-,-,-,-"
        );
    }
}

/// One MCA label as a track file states it, whatever its dictionary entry: labels KDCP has no
/// name for (D-BOX, sign language, other makers' soundfields) survive a re-wrap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McaLabel {
    pub dictionary_id: Ul,
    /// Tag symbol with its prefix, e.g. `sg51`, `chL`.
    pub symbol: String,
    pub name: String,
    /// RFC 5646 spoken language, when stated.
    pub language: Option<String>,
}

/// Every MCA label of a sound track file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct McaLabels {
    pub soundfields: Vec<McaLabel>,
    /// (1-based channel, label, index into `soundfields`).
    pub channels: Vec<(u32, McaLabel, Option<usize>)>,
}

impl From<Mca> for McaLabels {
    fn from(m: Mca) -> Self {
        let label = |dictionary_id, symbol: String, name: &str| McaLabel {
            dictionary_id,
            symbol,
            name: name.to_string(),
            language: Some(m.language.clone()),
        };
        McaLabels {
            soundfields: vec![label(
                m.soundfield.dictionary_id(),
                format!("sg{}", m.soundfield.symbol()),
                m.soundfield.name(),
            )],
            channels: m
                .channels
                .iter()
                .enumerate()
                .filter_map(|(i, c)| c.map(|c| (i as u32 + 1, c)))
                .map(|(n, c)| {
                    (
                        n,
                        label(c.dictionary_id(), c.tag_symbol(), c.name()),
                        Some(0),
                    )
                })
                .collect(),
        }
    }
}

/// What an IMF sound track holds (ST 2067-2 annex, ST 2067-8): exactly these channels, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImfSoundfield {
    Stereo,
    FiveOne,
    SevenOneDs,
    /// Hearing-impaired mix, one channel.
    Hi,
    /// Visually-impaired narration, one channel.
    Vin,
}

impl ImfSoundfield {
    pub fn channels(self) -> &'static [McaChannel] {
        use McaChannel::*;
        match self {
            ImfSoundfield::Stereo => &[L, R],
            ImfSoundfield::FiveOne => &[L, R, C, Lfe, Ls, Rs],
            ImfSoundfield::SevenOneDs => &[L, R, C, Lfe, Lss, Rss, Lrs, Rrs],
            ImfSoundfield::Hi => &[Hi],
            ImfSoundfield::Vin => &[Vin],
        }
    }

    pub fn labels(self, language: &str) -> McaLabels {
        // The IMF register's own soundfields: 06 0e 2b 34 04 01 01 0d 03 02 02 20 xx.
        let imf = |n| {
            [
                0x06, 0x0e, 0x2b, 0x34, 0x04, 0x01, 0x01, 0x0d, 0x03, 0x02, 0x02, 0x20, n, 0, 0, 0,
            ]
        };
        let (dictionary_id, symbol, name) = match self {
            ImfSoundfield::Stereo => (imf(0x01), "sgST", "Standard Stereo"),
            ImfSoundfield::FiveOne => (Soundfield::FiveOne.dictionary_id(), "sg51", "5.1"),
            ImfSoundfield::SevenOneDs => (Soundfield::SevenOneDs.dictionary_id(), "sg71", "7.1DS"),
            ImfSoundfield::Hi => (imf(0x0b), "sgHI", "Hearing Impaired"),
            ImfSoundfield::Vin => (imf(0x0c), "sgVIN", "Visually Impaired Narrative"),
        };
        let label = |dictionary_id, symbol: String, name: &str| McaLabel {
            dictionary_id,
            symbol,
            name: name.to_string(),
            language: Some(language.to_string()),
        };
        McaLabels {
            soundfields: vec![label(dictionary_id, symbol.into(), name)],
            channels: (1..)
                .zip(self.channels())
                .map(|(n, c)| {
                    (
                        n,
                        label(c.dictionary_id(), c.tag_symbol(), c.name()),
                        Some(0),
                    )
                })
                .collect(),
        }
    }
}
