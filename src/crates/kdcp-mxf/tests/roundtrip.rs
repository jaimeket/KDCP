//! Write track files and read them back with our own reader.

use kdcp_core::FrameRate;
use kdcp_j2k::{J2kEncoder, J2kParams, OpenJpeg, Xyz12Image};
use kdcp_mxf::{
    ContentKey, Descriptor, Error, Essence, PictureInfo, SoundInfo, TrackFile, TrackFileWriter,
    WriterOptions, ul,
};

fn frames(n: u32) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let mut img = Xyz12Image::new(256, 128);
            for (p, px) in img.data_mut().as_chunks_mut::<3>().0.iter_mut().enumerate() {
                *px = [
                    ((p as u32 * 7 + i * 300) % 4096) as u16,
                    2000,
                    (i * 100) as u16,
                ];
            }
            OpenJpeg
                .encode(&img, &J2kParams::cinema_2k(150, FrameRate::FPS_24))
                .unwrap()
        })
        .collect()
}

#[test]
fn picture_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pic.mxf");
    let input = frames(5);
    let opts = WriterOptions::default();
    let asset = opts.asset_id;
    let mut w = TrackFileWriter::create(
        &path,
        Essence::Picture(PictureInfo {
            edit_rate: FrameRate::FPS_24,
        }),
        opts,
    )
    .unwrap();
    for f in &input {
        w.write_frame(f).unwrap();
    }
    let summary = w.finish().unwrap();
    assert_eq!(summary.duration, 5);
    assert_eq!(summary.size, std::fs::metadata(&path).unwrap().len());

    let mut tf = TrackFile::open(&path).unwrap();
    assert_eq!(tf.asset_id(), asset);
    assert_eq!(tf.duration(), 5);
    assert_eq!(tf.edit_rate(), (24, 1));
    assert_eq!(
        tf.descriptor(),
        &Descriptor::Picture {
            width: 256,
            height: 128,
            rsiz: 3
        }
    );
    assert_eq!(tf.key_id(), None);
    assert_eq!(tf.product(), "KDCP");
    for (i, f) in input.iter().enumerate().rev() {
        assert_eq!(&tf.read_frame(i as u64, None).unwrap(), f, "frame {i}");
    }
    assert!(matches!(
        tf.read_frame(5, None),
        Err(Error::FrameOutOfRange(5))
    ));
}

#[test]
fn encrypted_picture_round_trip_and_wrong_key() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("enc.mxf");
    let input = frames(3);
    let key = ContentKey::generate();
    let opts = WriterOptions {
        key: Some(key.clone()),
        ..WriterOptions::default()
    };
    let mut w = TrackFileWriter::create(
        &path,
        Essence::Picture(PictureInfo {
            edit_rate: FrameRate::FPS_24,
        }),
        opts,
    )
    .unwrap();
    for f in &input {
        w.write_frame(f).unwrap();
    }
    assert_eq!(w.finish().unwrap().key_id, Some(key.id));

    let mut tf = TrackFile::open(&path).unwrap();
    assert_eq!(tf.key_id(), Some(key.id));
    assert_eq!(tf.read_frame(2, Some(&key.key)).unwrap(), input[2]);
    assert!(matches!(tf.read_frame(0, None), Err(Error::NeedsKey)));
    assert!(matches!(
        tf.read_frame(0, Some(&[0; 16])),
        Err(Error::Integrity { frame: 0 })
    ));
}

#[test]
fn sound_round_trip_uses_constant_index() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("snd.mxf");
    let info = SoundInfo {
        edit_rate: FrameRate::FPS_24,
        sample_rate: 48_000,
        channels: 6,
        channel_assignment: Some(ul::CHANNELS_51),
        mca: None,
    };
    let mut w =
        TrackFileWriter::create(&path, Essence::Sound(info), WriterOptions::default()).unwrap();
    let blocks: Vec<Vec<u8>> = (0..4u8).map(|i| vec![i; 2000 * 6 * 3]).collect();
    for b in &blocks {
        w.write_frame(b).unwrap();
    }
    assert!(
        w.write_frame(&[0; 10]).is_err(),
        "edit units must be equal size"
    );
    w.finish().unwrap();

    let mut tf = TrackFile::open(&path).unwrap();
    assert_eq!(
        tf.descriptor(),
        &Descriptor::Sound {
            sample_rate: 48_000,
            channels: 6,
            bits: 24
        }
    );
    assert_eq!(tf.read_frame(3, None).unwrap(), blocks[3]);
}

#[test]
fn sound_labels_read_back_and_survive_a_rewrap() {
    use kdcp_mxf::mca::{Mca, McaLabel, McaLabels, Soundfield};
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, mca: Option<McaLabels>| {
        let path = dir.path().join(name);
        let info = SoundInfo {
            edit_rate: FrameRate::FPS_24,
            sample_rate: 48_000,
            channels: 16,
            channel_assignment: None,
            mca,
        };
        let mut w =
            TrackFileWriter::create(&path, Essence::Sound(info), WriterOptions::default()).unwrap();
        w.write_frame(&vec![0; 2000 * 16 * 3]).unwrap();
        w.finish().unwrap();
        TrackFile::open(&path).unwrap()
    };
    let mut labels: McaLabels = Mca::standard(Soundfield::SevenOneDs, 16, "es").into();
    // A label KDCP has no name for.
    labels.channels.push((
        15,
        McaLabel {
            dictionary_id: [7; 16],
            symbol: "SLVS".into(),
            name: "Sign Language Video Stream".into(),
            language: None,
        },
        None,
    ));
    let first = write("a.mxf", Some(labels.clone()));
    assert_eq!(first.mca(), Some(&labels));
    assert_eq!(first.channel_assignment(), Some(ul::CHANNELS_WILD_TRACK));
    let again = write("b.mxf", first.mca().cloned());
    assert_eq!(again.mca(), Some(&labels));
    assert_eq!(write("c.mxf", None).mca(), None);
}
