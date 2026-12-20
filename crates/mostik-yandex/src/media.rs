//! What the web client says of a video it sends: `MiscFile.PreviewHint.VideoPreview`, the size of
//! its picture and its length, read here from the headers of an MP4 or QuickTime file (`moov`).
//! The web client also sends a `BlurHash` (a ThumbHash of a frame): that needs a frame decoded,
//! so it is left out, as Telemost allows.
//!
//! Only the few boxes that say it are read, each where the ones around it say it is: not the sample
//! tables, which in a long film are megabytes. The reading is held to [`READS`] reads of
//! [`BYTES`] in all; a file that would take more goes without a hint.

use std::future::Future;

use serde_json::{Value, json};

use crate::web::DiskFile;

/// The size of the picture of a video as shown (turned as its track says) and its length, when
/// its headers say it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMeta {
    pub width: u32,
    pub height: u32,
    pub duration_ms: Option<u64>,
}

impl VideoMeta {
    /// `PreviewHint` of `MiscFile`, as the web client writes it; without `DurationMs` when the
    /// length is not known.
    pub fn preview_hint(self) -> Value {
        let mut preview = json!({ "Width": self.width, "Height": self.height });
        if let Some(ms) = self.duration_ms {
            preview["DurationMs"] = json!(ms);
        }
        json!({ "VideoPreview": preview })
    }
}

/// Where the headers of a video are read from: `len` bytes from byte `at`, `None` when there are
/// not as many or they cannot be read.
pub trait ReadAt {
    fn read_at(&self, at: u64, len: usize) -> impl Future<Output = Option<Vec<u8>>> + Send;
}

impl ReadAt for DiskFile {
    fn read_at(&self, at: u64, len: usize) -> impl Future<Output = Option<Vec<u8>>> + Send {
        DiskFile::read_at(self, at, len)
    }
}

/// How many reads the headers may take, and how many bytes in all.
const READS: u32 = 256;
const BYTES: usize = 64 * 1024;

/// How many boxes are looked through at one level.
const BOXES: usize = 64;

/// The largest number JavaScript holds exactly: a length past it is not one.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// A file read within [`READS`] and [`BYTES`].
struct Budget<'a, R> {
    file: &'a R,
    reads: u32,
    bytes: usize,
}

impl<R: ReadAt> Budget<'_, R> {
    async fn read(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        self.reads = self.reads.checked_sub(1)?;
        self.bytes = self.bytes.checked_sub(len)?;
        self.file.read_at(at, len).await
    }

    /// The boxes between `start` and `end`, each with its type and where its body begins and ends.
    async fn boxes(&mut self, start: u64, end: u64) -> Option<Vec<([u8; 4], u64, u64)>> {
        let (mut found, mut at) = (Vec::new(), start);
        while at < end && found.len() < BOXES {
            let left = end - at;
            let head = self.read(at, left.min(16) as usize).await?;
            let (kind, header, length) = box_head(&head, left)?;
            found.push((kind, at + header, at + length));
            at += length;
        }
        Some(found)
    }

    /// The body of the first box `kind` of `boxes`, at most `most` bytes of it.
    async fn body(&mut self, boxes: &[([u8; 4], u64, u64)], kind: &[u8; 4], most: usize) -> Option<Vec<u8>> {
        let &(_, start, end) = boxes.iter().find(|(k, ..)| k == kind)?;
        self.read(start, (end - start).min(most as u64) as usize).await
    }
}

/// [`VideoMeta`] of MP4 or QuickTime file `file` of `size` bytes; `None` for another format, a
/// file it cannot be read from, or one whose headers say what is not so.
pub async fn video_meta<R: ReadAt>(file: &R, size: u64) -> Option<VideoMeta> {
    let mut file = Budget {
        file,
        reads: READS,
        bytes: BYTES,
    };
    let top = file.boxes(0, size).await?;
    let &(_, start, end) = top.iter().find(|(kind, ..)| kind == b"moov")?;
    let moov = file.boxes(start, end).await?;
    let duration_ms = movie_length(&file.body(&moov, b"mvhd", 32).await?)?;
    for &(kind, start, end) in &moov {
        if &kind != b"trak" {
            continue;
        }
        let trak = file.boxes(start, end).await?;
        let Some(&(_, mdia_start, mdia_end)) = trak.iter().find(|(k, ..)| k == b"mdia") else {
            continue;
        };
        let mdia = file.boxes(mdia_start, mdia_end).await?;
        if file.body(&mdia, b"hdlr", 12).await?.get(8..12) != Some(b"vide") {
            continue;
        }
        // A track whose header this does not read: maybe the next one.
        let Some((width, height)) = file.body(&trak, b"tkhd", 96).await.as_deref().and_then(picture) else {
            continue;
        };
        return Some(VideoMeta {
            width,
            height,
            duration_ms,
        });
    }
    None
}

/// How long the headers may take to read: a hint is not worth holding a sending up.
pub const HINT_TIME: std::time::Duration = std::time::Duration::from_secs(3);

/// `PreviewHint` of a video of `size` bytes ([`video_meta`]), read from the file `opening` gives
/// (`None`: none to read), unless opening it and reading its headers take longer than
/// [`HINT_TIME`]: then none, and the file goes as any other.
pub async fn preview_hint<R: ReadAt>(opening: impl Future<Output = Option<R>>, size: u64) -> Option<Value> {
    hint_within(opening, size, HINT_TIME).await
}

async fn hint_within<R: ReadAt>(
    opening: impl Future<Output = Option<R>>,
    size: u64,
    limit: std::time::Duration,
) -> Option<Value> {
    let reading = async { video_meta(&opening.await?, size).await };
    tokio::time::timeout(limit, reading)
        .await
        .ok()
        .flatten()
        .map(VideoMeta::preview_hint)
}

/// The type of a box beginning with `head`, the length of its header and its whole length; `left`
/// is how many bytes there are from its start to the end of what holds it.
fn box_head(head: &[u8], left: u64) -> Option<([u8; 4], u64, u64)> {
    let size = u32::from_be_bytes(head.get(..4)?.try_into().ok()?);
    let kind: [u8; 4] = head.get(4..8)?.try_into().ok()?;
    let (header, length) = match size {
        // To the end of the file.
        0 => (8, left),
        1 => (16, u64::from_be_bytes(head.get(8..16)?.try_into().ok()?)),
        size => (8, u64::from(size)),
    };
    (length >= header && length <= left).then_some((kind, header, length))
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

/// The length of the film from the body of `mvhd` (versions 0 and 1 only: `None` for another),
/// in milliseconds rounded as the web client rounds them; `Some(None)` when it says none (all
/// ones), has no time scale or one that makes no sense.
fn movie_length(mvhd: &[u8]) -> Option<Option<u64>> {
    let (timescale, duration) = match mvhd.first()? {
        0 => {
            let duration = u32_at(mvhd, 16)?;
            (u32_at(mvhd, 12)?, (duration != u32::MAX).then_some(u64::from(duration)))
        }
        1 => (u32_at(mvhd, 20)?, Some(u64_at(mvhd, 24)?).filter(|&d| d != u64::MAX)),
        _ => return None,
    };
    Some(duration.and_then(|duration| millis(duration, timescale)))
}

/// `duration` units of `timescale` a second in milliseconds, rounded half up as `Math.round` does;
/// `None` without a time scale or past what JavaScript holds.
fn millis(duration: u64, timescale: u32) -> Option<u64> {
    let timescale = u128::from(timescale);
    if timescale == 0 {
        return None;
    }
    let ms = (u128::from(duration) * 1000 + timescale / 2) / timescale;
    u64::try_from(ms).ok().filter(|&ms| ms <= MAX_SAFE_INTEGER)
}

/// The size of the picture of a video track as shown, from the body of its `tkhd` (versions 0 and 1
/// only): its size, turned a quarter when its matrix turns it so (an upright phone video).
fn picture(tkhd: &[u8]) -> Option<(u32, u32)> {
    let matrix =
        4 + match tkhd.first()? {
            0 => 20,
            1 => 32,
            _ => return None,
        } + 16;
    let (a, b) = (u32_at(tkhd, matrix)? as i32, u32_at(tkhd, matrix + 4)? as i32);
    // 16.16 fixed point: the whole pixels.
    let (width, height) = (u32_at(tkhd, matrix + 36)? >> 16, u32_at(tkhd, matrix + 40)? >> 16);
    if width == 0 || height == 0 {
        return None;
    }
    Some(if a == 0 && b != 0 {
        (height, width)
    } else {
        (width, height)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        [&((body.len() + 8) as u32).to_be_bytes()[..], kind, body].concat()
    }

    fn mvhd(timescale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 100];
        body[12..16].copy_from_slice(&timescale.to_be_bytes());
        body[16..20].copy_from_slice(&duration.to_be_bytes());
        boxed(b"mvhd", &body)
    }

    fn mvhd_v1(timescale: u32, duration: u64) -> Vec<u8> {
        let mut body = vec![0u8; 112];
        body[0] = 1;
        body[20..24].copy_from_slice(&timescale.to_be_bytes());
        body[24..32].copy_from_slice(&duration.to_be_bytes());
        boxed(b"mvhd", &body)
    }

    /// A track of `handler` with a picture `width` × `height`, turned a quarter when `turned`,
    /// its `tkhd` of `version`.
    fn trak_v(handler: &[u8; 4], width: u32, height: u32, turned: bool, version: u8) -> Vec<u8> {
        let matrix = 4 + if version == 1 { 32 } else { 20 } + 16;
        let mut tkhd = vec![0u8; matrix + 44];
        tkhd[0] = version;
        let one = 0x0001_0000u32;
        let (a, b, c, d) = if turned {
            (0, one, (-1i32 << 16) as u32, 0)
        } else {
            (one, 0, 0, one)
        };
        for (i, v) in [a, b, 0, c, d, 0, 0, 0, 0x4000_0000].iter().enumerate() {
            tkhd[matrix + i * 4..matrix + i * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        tkhd[matrix + 36..matrix + 40].copy_from_slice(&(width << 16).to_be_bytes());
        tkhd[matrix + 40..matrix + 44].copy_from_slice(&(height << 16).to_be_bytes());
        let mut hdlr = vec![0u8; 24];
        hdlr[8..12].copy_from_slice(handler);
        let mdia = boxed(b"mdia", &[boxed(b"mdhd", &[0; 24]), boxed(b"hdlr", &hdlr)].concat());
        boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat())
    }

    fn trak(handler: &[u8; 4], width: u32, height: u32, turned: bool) -> Vec<u8> {
        trak_v(handler, width, height, turned, 0)
    }

    async fn meta_of(file: Vec<u8>) -> Option<VideoMeta> {
        let size = file.len() as u64;
        video_meta(&DiskFile::Memory(file.into()), size).await
    }

    fn ftyp() -> Vec<u8> {
        boxed(b"ftyp", b"isom\0\0\x02\0")
    }

    fn meta(width: u32, height: u32, duration_ms: Option<u64>) -> Option<VideoMeta> {
        Some(VideoMeta {
            width,
            height,
            duration_ms,
        })
    }

    #[tokio::test]
    async fn the_picture_and_length_come_from_the_headers() {
        let moov = boxed(
            b"moov",
            &[
                mvhd(600, 18_000),
                trak(b"soun", 0, 0, false),
                trak(b"vide", 540, 960, false),
            ]
            .concat(),
        );
        let mdat = boxed(b"mdat", &[7u8; 5000]);
        // `moov` before the media, or after it (as a camera writes it).
        assert_eq!(
            meta_of([ftyp(), moov.clone(), mdat.clone()].concat()).await,
            meta(540, 960, Some(30_000))
        );
        assert_eq!(
            meta_of([ftyp(), mdat.clone(), moov].concat()).await,
            meta(540, 960, Some(30_000))
        );
        // An upright phone video: the track is stored lying and turned by its matrix.
        let turned = boxed(b"moov", &[mvhd(1000, 1500), trak(b"vide", 1920, 1080, true)].concat());
        assert_eq!(meta_of([ftyp(), turned].concat()).await, meta(1080, 1920, Some(1500)));
        // Version 1 of both boxes.
        let v1 = boxed(
            b"moov",
            &[mvhd_v1(90_000, 90_000 * 61), trak_v(b"vide", 640, 480, false, 1)].concat(),
        );
        assert_eq!(meta_of([ftyp(), v1].concat()).await, meta(640, 480, Some(61_000)));
        // A video track whose header this does not read, then one it does.
        let two = boxed(
            b"moov",
            &[
                mvhd(600, 600),
                trak_v(b"vide", 640, 480, false, 3),
                trak(b"vide", 0, 480, false),
                trak(b"vide", 320, 240, false),
            ]
            .concat(),
        );
        assert_eq!(meta_of([ftyp(), two].concat()).await, meta(320, 240, Some(1000)));
        // Sound alone, no `moov`, another format.
        let sound = boxed(b"moov", &[mvhd(1000, 1500), trak(b"soun", 0, 0, false)].concat());
        assert_eq!(meta_of([ftyp(), sound].concat()).await, None);
        assert_eq!(meta_of([ftyp(), mdat].concat()).await, None);
        assert_eq!(meta_of(b"\x1aE\xdf\xa3 webm".to_vec()).await, None);
        assert_eq!(meta_of(Vec::new()).await, None);
    }

    #[tokio::test]
    async fn a_length_said_wrong_is_left_out() {
        let with = |mvhd: Vec<u8>| boxed(b"moov", &[mvhd, trak(b"vide", 640, 480, false)].concat());
        // Not known (all ones), no time scale: the picture goes without a length.
        assert_eq!(
            meta_of([ftyp(), with(mvhd(600, u32::MAX))].concat()).await,
            meta(640, 480, None)
        );
        assert_eq!(
            meta_of([ftyp(), with(mvhd_v1(600, u64::MAX))].concat()).await,
            meta(640, 480, None)
        );
        assert_eq!(
            meta_of([ftyp(), with(mvhd(0, 600))].concat()).await,
            meta(640, 480, None)
        );
        // Past what JavaScript holds.
        assert_eq!(
            meta_of([ftyp(), with(mvhd_v1(1, u64::MAX - 1))].concat()).await,
            meta(640, 480, None)
        );
        // A version this does not know: no hint at all; a track of one: not taken.
        let mut unknown = mvhd(600, 600);
        unknown[8] = 2;
        assert_eq!(meta_of([ftyp(), with(unknown)].concat()).await, None);
        let odd = boxed(b"moov", &[mvhd(600, 600), trak_v(b"vide", 640, 480, false, 3)].concat());
        assert_eq!(meta_of([ftyp(), odd].concat()).await, None);
    }

    #[test]
    fn milliseconds_are_rounded_as_the_web_client_rounds_them() {
        // 89999/90000 s is 999.99 ms: the web client says 1000.
        assert_eq!(millis(89_999, 90_000), Some(1000));
        assert_eq!(millis(45_000, 90_000), Some(500));
        assert_eq!(millis(1, 3), Some(333));
        assert_eq!(millis(2, 3), Some(667));
        assert_eq!(millis(5, 0), None);
        assert_eq!(millis(u64::MAX, 1), None);
    }

    /// A file that answers each read after `delay`, noting where it was and how long.
    struct Slow {
        file: DiskFile,
        delay: std::time::Duration,
        reads: std::sync::Mutex<Vec<(u64, usize)>>,
    }

    impl Slow {
        fn new(file: Vec<u8>, delay: std::time::Duration) -> Self {
            Self {
                file: DiskFile::Memory(file.into()),
                delay,
                reads: Default::default(),
            }
        }

        fn reads(&self) -> Vec<(u64, usize)> {
            self.reads.lock().unwrap().clone()
        }
    }

    impl ReadAt for Slow {
        fn read_at(&self, at: u64, len: usize) -> impl Future<Output = Option<Vec<u8>>> + Send {
            self.reads.lock().unwrap().push((at, len));
            async move {
                tokio::time::sleep(self.delay).await;
                self.file.read_at(at, len).await
            }
        }
    }

    #[tokio::test]
    async fn only_the_boxes_that_say_it_are_read() {
        // A `moov` with large sample tables: they are not read.
        let stbl = boxed(b"stbl", &vec![0u8; 4 * 1024 * 1024]);
        let mut trak = trak(b"vide", 540, 960, false);
        trak = boxed(b"trak", &[&trak[8..], &stbl[..]].concat());
        let head = [ftyp(), boxed(b"mdat", &[0; 1000])].concat();
        let moov = boxed(b"moov", &[mvhd(600, 600), trak].concat());
        // Where the sample table's body lies in the file.
        let tables = {
            let at = head.len() + moov.len() - stbl.len() + 8;
            (at as u64, (at + stbl.len() - 8) as u64)
        };
        let file = [head, moov].concat();
        let size = file.len() as u64;
        let slow = Slow::new(file, std::time::Duration::ZERO);
        assert_eq!(video_meta(&slow, size).await, meta(540, 960, Some(1000)));
        let reads = slow.reads();
        // A few hundred bytes in all, of box heads and the few bodies: none begins in the tables.
        assert!(reads.iter().map(|&(_, len)| len).sum::<usize>() < 1024, "{reads:?}");
        assert!(
            reads.iter().all(|&(at, _)| at < tables.0 || at >= tables.1),
            "{reads:?}"
        );
        // The heads of the boxes of the top level, each where the one before ends.
        assert_eq!(reads[..3].iter().map(|&(at, _)| at).collect::<Vec<_>>(), [0, 16, 1024]);
        // Too many boxes to look through: given up within the reads allowed, no hint.
        let many: Vec<u8> = (0..300).flat_map(|_| boxed(b"free", &[])).collect();
        let file = [ftyp(), many].concat();
        let size = file.len() as u64;
        let slow = Slow::new(file, std::time::Duration::ZERO);
        assert_eq!(video_meta(&slow, size).await, None);
        assert!(slow.reads().len() <= BOXES);
    }

    #[tokio::test]
    async fn a_file_slow_to_read_goes_without_a_hint() {
        let file = [
            ftyp(),
            boxed(b"moov", &[mvhd(600, 600), trak(b"vide", 640, 480, false)].concat()),
        ]
        .concat();
        let size = file.len() as u64;
        let limit = std::time::Duration::from_millis(50);
        let started = std::time::Instant::now();
        let slow = Slow::new(file.clone(), std::time::Duration::from_secs(10));
        assert_eq!(hint_within(async { Some(slow) }, size, limit).await, None);
        // Or slow to open.
        let quick = || Slow::new(file.clone(), std::time::Duration::ZERO);
        let opening = async {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            Some(quick())
        };
        assert_eq!(hint_within(opening, size, limit).await, None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        let five = std::time::Duration::from_secs(5);
        assert!(hint_within(async { Some(quick()) }, size, five).await.is_some());
        // Nothing to read it from.
        assert_eq!(hint_within(async { None::<Slow> }, size, five).await, None);
    }

    #[test]
    fn a_box_says_its_size_in_any_of_its_ways() {
        assert_eq!(box_head(&boxed(b"free", b"ab"), 100), Some((*b"free", 8, 10)));
        let large = [&1u32.to_be_bytes()[..], b"mdat", &20u64.to_be_bytes()].concat();
        assert_eq!(box_head(&large, 100), Some((*b"mdat", 16, 20)));
        assert_eq!(
            box_head(&[0, 0, 0, 0, b'm', b'd', b'a', b't'], 50),
            Some((*b"mdat", 8, 50))
        );
        // Longer than what holds it, or shorter than its own header.
        assert_eq!(box_head(&boxed(b"free", b"ab"), 5), None);
        assert_eq!(box_head(&[0, 0, 0, 4, b'f', b'r', b'e', b'e'], 100), None);
    }

    #[test]
    fn the_hint_is_written_as_the_web_client_writes_it() {
        assert_eq!(
            meta(540, 960, Some(30_000)).unwrap().preview_hint(),
            json!({"VideoPreview": {"Width": 540, "Height": 960, "DurationMs": 30_000}})
        );
        assert_eq!(
            meta(540, 960, None).unwrap().preview_hint(),
            json!({"VideoPreview": {"Width": 540, "Height": 960}})
        );
    }
}
