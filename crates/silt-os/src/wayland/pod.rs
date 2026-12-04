//! The few SPA pods a screen cast's consumer sends and reads: the formats
//! it takes, the buffers it wants, and the format the producer chose. The
//! layout is SPA's (spa/pod/pod.h): an 8-byte header of body size and type,
//! then the body, padded to 8 bytes.

/// SPA's pod types (spa/utils/type.h).
mod kind {
    pub const ID: u32 = 3;
    pub const INT: u32 = 4;
    pub const LONG: u32 = 5;
    pub const RECTANGLE: u32 = 10;
    pub const FRACTION: u32 = 11;
    pub const OBJECT: u32 = 15;
    pub const CHOICE: u32 = 19;
    pub const OBJECT_FORMAT: u32 = 0x40003;
    pub const OBJECT_PARAM_BUFFERS: u32 = 0x40004;
    pub const OBJECT_PARAM_META: u32 = 0x40005;
}

/// `enum spa_param_type`.
pub const PARAM_ENUM_FORMAT: u32 = 3;
pub const PARAM_FORMAT: u32 = 4;
pub const PARAM_BUFFERS: u32 = 5;
pub const PARAM_META: u32 = 6;

/// `enum spa_meta_type`'s crop, which says where in a frame the picture is,
/// and the size of its `struct spa_meta_region`.
pub const META_VIDEO_CROP: u32 = 2;
const META_REGION_SIZE: u32 = 16;
const PARAM_META_TYPE: u32 = 1;
const PARAM_META_SIZE: u32 = 2;

/// `enum spa_format` keys.
const FORMAT_MEDIA_TYPE: u32 = 1;
const FORMAT_MEDIA_SUBTYPE: u32 = 2;
const FORMAT_VIDEO_FORMAT: u32 = 0x20001;
const FORMAT_VIDEO_MODIFIER: u32 = 0x20002;
const FORMAT_VIDEO_SIZE: u32 = 0x20003;
const FORMAT_VIDEO_FRAMERATE: u32 = 0x20004;
const MEDIA_TYPE_VIDEO: u32 = 2;
const MEDIA_SUBTYPE_RAW: u32 = 1;

/// `enum spa_choice_type`.
const CHOICE_RANGE: u32 = 1;
const CHOICE_ENUM: u32 = 3;
const CHOICE_FLAGS: u32 = 4;

const BUFFERS_DATA_TYPE: u32 = 6;
/// `enum spa_data_type`: memory Silt can read without a GPU.
pub const DATA_MEM_PTR: u32 = 1;
pub const DATA_MEM_FD: u32 = 2;

/// The 32-bit packed formats Silt reads (`enum spa_video_format`), named
/// by their bytes in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum VideoFormat {
    Rgbx = 7,
    Bgrx = 8,
    Xrgb = 9,
    Xbgr = 10,
    Rgba = 11,
    Bgra = 12,
    Argb = 13,
    Abgr = 14,
}

impl VideoFormat {
    /// Compositors send BGRx or BGRA most often, so those come first.
    pub const ALL: [Self; 8] = [Self::Bgrx, Self::Bgra, Self::Rgbx, Self::Rgba, Self::Xrgb, Self::Argb, Self::Xbgr, Self::Abgr];

    fn from_id(id: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|format| *format as u32 == id)
    }

    /// Where red, green and blue sit in a pixel's four bytes.
    const fn channels(self) -> [usize; 3] {
        match self {
            Self::Rgbx | Self::Rgba => [0, 1, 2],
            Self::Bgrx | Self::Bgra => [2, 1, 0],
            Self::Xrgb | Self::Argb => [1, 2, 3],
            Self::Xbgr | Self::Abgr => [3, 2, 1],
        }
    }
}

/// The format a producer settled on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoInfo {
    pub format: VideoFormat,
    pub width: u32,
    pub height: u32,
    /// Set when the frames come as DMA-BUFs with this modifier, which Silt
    /// doesn't read.
    pub modifier: Option<u64>,
}

#[derive(Debug, Default)]
struct Writer(Vec<u8>);

impl Writer {
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_ne_bytes());
    }

    fn pad(&mut self) {
        while !self.0.len().is_multiple_of(8) {
            self.0.push(0);
        }
    }

    /// A pod whose body `body` writes, with its size filled in after.
    fn pod(&mut self, kind: u32, body: impl FnOnce(&mut Self)) {
        let at = self.0.len();
        self.u32(0);
        self.u32(kind);
        body(self);
        let size = u32::try_from(self.0.len() - at - 8).unwrap_or(u32::MAX);
        self.0[at..at + 4].copy_from_slice(&size.to_ne_bytes());
        self.pad();
    }

    fn id(&mut self, value: u32) {
        self.pod(kind::ID, |w| w.u32(value));
    }

    /// A choice of `values`, each `child_size` bytes of type `child`.
    fn choice(&mut self, choice: u32, child: u32, child_size: u32, values: &[&[u32]]) {
        self.pod(kind::CHOICE, |w| {
            w.u32(choice);
            w.u32(0);
            w.u32(child_size);
            w.u32(child);
            for value in values {
                value.iter().for_each(|word| w.u32(*word));
            }
        });
    }

    fn object(&mut self, object: u32, id: u32, properties: impl FnOnce(&mut Self)) {
        self.pod(kind::OBJECT, |w| {
            w.u32(object);
            w.u32(id);
            properties(w);
        });
    }

    fn property(&mut self, key: u32, value: impl FnOnce(&mut Self)) {
        self.u32(key);
        self.u32(0);
        value(self);
    }
}

/// The `EnumFormat` a consumer offers: raw video in any 32-bit packed
/// format, any size, with no modifier, so the producer sends frames in
/// shared memory rather than as DMA-BUFs.
pub fn enum_format() -> Vec<u8> {
    let mut w = Writer::default();
    w.object(kind::OBJECT_FORMAT, PARAM_ENUM_FORMAT, |w| {
        w.property(FORMAT_MEDIA_TYPE, |w| w.id(MEDIA_TYPE_VIDEO));
        w.property(FORMAT_MEDIA_SUBTYPE, |w| w.id(MEDIA_SUBTYPE_RAW));
        w.property(FORMAT_VIDEO_FORMAT, |w| {
            let first = VideoFormat::ALL[0] as u32;
            let ids: Vec<[u32; 1]> =
                std::iter::once(first).chain(VideoFormat::ALL.map(|format| format as u32)).map(|id| [id]).collect();
            let values: Vec<&[u32]> = ids.iter().map(<[u32; 1]>::as_slice).collect();
            w.choice(CHOICE_ENUM, kind::ID, 4, &values);
        });
        w.property(FORMAT_VIDEO_SIZE, |w| {
            w.choice(CHOICE_RANGE, kind::RECTANGLE, 8, &[&[1280, 800], &[1, 1], &[16384, 16384]]);
        });
        w.property(FORMAT_VIDEO_FRAMERATE, |w| {
            w.choice(CHOICE_RANGE, kind::FRACTION, 8, &[&[30, 1], &[0, 1], &[240, 1]]);
        });
    });
    w.0
}

/// The `Buffers` a consumer asks for: shared memory, mapped by PipeWire.
pub fn buffers() -> Vec<u8> {
    let mut w = Writer::default();
    w.object(kind::OBJECT_PARAM_BUFFERS, PARAM_BUFFERS, |w| {
        w.property(BUFFERS_DATA_TYPE, |w| {
            let mask = 1 << DATA_MEM_PTR | 1 << DATA_MEM_FD;
            w.choice(CHOICE_FLAGS, kind::INT, 4, &[&[mask]]);
        });
    });
    w.0
}

/// The `Meta` a consumer asks for: the crop, as a window cast in a frame
/// bigger than the window says where the window is.
pub fn crop_meta() -> Vec<u8> {
    let mut w = Writer::default();
    w.object(kind::OBJECT_PARAM_META, PARAM_META, |w| {
        w.property(PARAM_META_TYPE, |w| w.id(META_VIDEO_CROP));
        w.property(PARAM_META_SIZE, |w| w.pod(kind::INT, |w| w.u32(META_REGION_SIZE)));
    });
    w.0
}

/// The part of a frame that holds the picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn u32_at(&self, at: usize) -> Option<u32> {
        Some(u32::from_ne_bytes(self.0.get(at..at + 4)?.try_into().ok()?))
    }

    /// The pod at the start, as its type and body, and what follows it.
    fn pod(bytes: &'a [u8]) -> Option<(u32, &'a [u8], &'a [u8])> {
        let reader = Reader(bytes);
        let size = usize::try_from(reader.u32_at(0)?).ok()?;
        let kind = reader.u32_at(4)?;
        let body = bytes.get(8..8usize.checked_add(size)?)?;
        let next = (8 + size).next_multiple_of(8).min(bytes.len());
        Some((kind, body, &bytes[next..]))
    }
}

/// A value, or a choice's default, read as `words` 32-bit words.
fn value(kind: u32, body: &[u8], want: u32, words: usize) -> Option<Vec<u32>> {
    let (kind, body) = if kind == self::kind::CHOICE {
        let reader = Reader(body);
        let child_size = usize::try_from(reader.u32_at(8)?).ok()?;
        let child = reader.u32_at(12)?;
        (child, body.get(16..16 + child_size)?)
    } else {
        (kind, body)
    };
    if kind != want {
        return None;
    }
    let reader = Reader(body);
    (0..words).map(|word| reader.u32_at(word * 4)).collect()
}

/// The video format a `Format` pod settles, if it's one Silt reads.
pub fn parse_format(pod: &[u8]) -> Option<VideoInfo> {
    let (kind, body, _) = Reader::pod(pod)?;
    if kind != kind::OBJECT || Reader(body).u32_at(0)? != kind::OBJECT_FORMAT {
        return None;
    }
    let (mut format, mut size, mut modifier, mut video) = (None, None, None, false);
    let mut rest = body.get(8..)?;
    while rest.len() >= 16 {
        let key = Reader(rest).u32_at(0)?;
        let (kind, value_body, next) = Reader::pod(&rest[8..])?;
        match key {
            FORMAT_MEDIA_TYPE => video = value(kind, value_body, self::kind::ID, 1) == Some(vec![MEDIA_TYPE_VIDEO]),
            FORMAT_VIDEO_FORMAT => format = value(kind, value_body, self::kind::ID, 1).and_then(|id| VideoFormat::from_id(id[0])),
            FORMAT_VIDEO_SIZE => size = value(kind, value_body, self::kind::RECTANGLE, 2),
            FORMAT_VIDEO_MODIFIER => {
                modifier = value(kind, value_body, self::kind::LONG, 2).map(|w| u64::from(w[0]) | u64::from(w[1]) << 32);
            }
            _ => {}
        }
        rest = next;
    }
    let size = size?;
    video.then_some(VideoInfo { format: format?, width: size[0], height: size[1], modifier })
}

/// A frame's picture: where it is in the frame, and its pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One frame's pixels as RGBA, from `data` with `stride` bytes a row, cut
/// to `crop` where the producer gave one.
pub fn to_rgba(info: &VideoInfo, stride: usize, data: &[u8], crop: Option<Crop>) -> Option<Picture> {
    let (width, height) = (usize::try_from(info.width).ok()?, usize::try_from(info.height).ok()?);
    let stride = if stride == 0 { width * 4 } else { stride };
    if stride < width * 4 || data.len() < stride * height.saturating_sub(1) + width * 4 {
        return None;
    }
    let (x, y, w, h) = match crop {
        Some(crop) if crop.width > 0 && crop.height > 0 => {
            let x = usize::try_from(crop.x).ok()?.min(width);
            let y = usize::try_from(crop.y).ok()?.min(height);
            (x, y, usize::try_from(crop.width).ok()?.min(width - x), usize::try_from(crop.height).ok()?.min(height - y))
        }
        _ => (0, 0, width, height),
    };
    if w == 0 || h == 0 {
        return None;
    }
    let [r, g, b] = info.format.channels();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in data.chunks(stride).skip(y).take(h) {
        for pixel in row[x * 4..(x + w) * 4].as_chunks::<4>().0 {
            rgba.extend_from_slice(&[pixel[r], pixel[g], pixel[b], u8::MAX]);
        }
    }
    Some(Picture {
        x: u32::try_from(x).ok()?,
        y: u32::try_from(y).ok()?,
        width: u32::try_from(w).ok()?,
        height: u32::try_from(h).ok()?,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(bytes: &[u8]) -> Vec<u32> {
        bytes.as_chunks::<4>().0.iter().map(|word| u32::from_ne_bytes(*word)).collect()
    }

    #[test]
    fn the_buffers_param_asks_for_shared_memory() {
        // Written out by hand from spa/pod/builder.h's layout.
        let expected = [
            48,
            kind::OBJECT,
            kind::OBJECT_PARAM_BUFFERS,
            PARAM_BUFFERS,
            BUFFERS_DATA_TYPE,
            0,
            20,
            kind::CHOICE,
            CHOICE_FLAGS,
            0,
            4,
            kind::INT,
            6,
            0,
        ];
        assert_eq!(words(&buffers()), expected);
    }

    #[test]
    fn every_pod_is_padded_to_eight_bytes() {
        let pod = enum_format();
        assert!(pod.len().is_multiple_of(8));
        let (kind, body, rest) = Reader::pod(&pod).expect("one pod");
        assert_eq!((kind, rest.len()), (kind::OBJECT, 0));
        assert_eq!(body.len() + 8, pod.len());
    }

    #[test]
    fn the_offer_reads_back_as_its_defaults() {
        let mut offer = enum_format();
        // The same pod, as a producer's `Format` would carry it.
        offer[12..16].copy_from_slice(&PARAM_FORMAT.to_ne_bytes());
        let info = parse_format(&offer).expect("a video format");
        assert_eq!(info, VideoInfo { format: VideoFormat::Bgrx, width: 1280, height: 800, modifier: None });
    }

    #[test]
    fn a_settled_format_is_read() {
        let mut w = Writer::default();
        w.object(kind::OBJECT_FORMAT, PARAM_FORMAT, |w| {
            w.property(FORMAT_MEDIA_TYPE, |w| w.id(MEDIA_TYPE_VIDEO));
            w.property(FORMAT_MEDIA_SUBTYPE, |w| w.id(MEDIA_SUBTYPE_RAW));
            w.property(FORMAT_VIDEO_FORMAT, |w| w.id(VideoFormat::Rgba as u32));
            w.property(FORMAT_VIDEO_MODIFIER, |w| {
                w.pod(kind::LONG, |w| {
                    w.u32(5);
                    w.u32(1)
                })
            });
            w.property(FORMAT_VIDEO_SIZE, |w| {
                w.pod(kind::RECTANGLE, |w| {
                    w.u32(640);
                    w.u32(480)
                })
            });
        });
        let info = parse_format(&w.0).expect("a video format");
        assert_eq!(info, VideoInfo { format: VideoFormat::Rgba, width: 640, height: 480, modifier: Some(1 << 32 | 5) });
        assert_eq!(parse_format(&buffers()), None, "not a format");
        assert_eq!(parse_format(&w.0[..20]), None, "cut short");
    }

    #[test]
    fn the_crop_meta_param_names_its_region() {
        let expected =
            [56, kind::OBJECT, kind::OBJECT_PARAM_META, PARAM_META, 1, 0, 4, kind::ID, 2, 0, 2, 0, 4, kind::INT, 16, 0];
        assert_eq!(words(&crop_meta()), expected);
    }

    #[test]
    fn pixels_come_out_as_rgba_whatever_their_order() {
        let info = |format| VideoInfo { format, width: 2, height: 2, modifier: None };
        // Two rows of two pixels, with four bytes of padding a row.
        let data = [1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0];
        let picture = to_rgba(&info(VideoFormat::Bgrx), 12, &data, None).expect("fits");
        assert_eq!((picture.x, picture.y, picture.width, picture.height), (0, 0, 2, 2));
        assert_eq!(picture.rgba, [3, 2, 1, 255, 7, 6, 5, 255, 11, 10, 9, 255, 15, 14, 13, 255]);
        let picture = to_rgba(&info(VideoFormat::Xrgb), 12, &data, None).expect("fits");
        assert_eq!(&picture.rgba[..4], [2, 3, 4, 255]);
        assert_eq!(to_rgba(&info(VideoFormat::Rgba), 12, &data[..19], None), None, "too short");
        assert_eq!(to_rgba(&info(VideoFormat::Rgba), 4, &data, None), None, "a stride under a row");
    }

    #[test]
    fn a_crop_cuts_the_picture_out() {
        let info = VideoInfo { format: VideoFormat::Rgba, width: 2, height: 2, modifier: None };
        let data = [1, 1, 1, 0, 2, 2, 2, 0, 3, 3, 3, 0, 4, 4, 4, 0];
        let cut = |x, y, width, height| {
            to_rgba(&info, 8, &data, Some(Crop { x, y, width, height })).map(|p| (p.x, p.y, p.width, p.height, p.rgba))
        };
        assert_eq!(cut(1, 1, 1, 1), Some((1, 1, 1, 1, vec![4, 4, 4, 255])));
        assert_eq!(cut(0, 1, 9, 9), Some((0, 1, 2, 1, vec![3, 3, 3, 255, 4, 4, 4, 255])), "held to the frame");
        assert_eq!(cut(0, 0, 0, 0).map(|p| (p.2, p.3)), Some((2, 2)), "an empty crop is none");
        assert_eq!(cut(2, 0, 1, 1), None, "nothing left");
        assert_eq!(cut(-1, 0, 1, 1), None);
    }
}
