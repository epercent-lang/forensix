//! videorec — recovers deleted video from dashcam SD cards and CCTV disks.
//!
//! The source is opened read-only. Recovery runs in three stages:
//! 1. file-system metadata (deleted FAT32/exFAT entries),
//!    then recorder-specific chunk formats (G-NET `.jdr`) over the whole volume,
//! 2. container carving (intact MP4/MOV/AVI),
//! 3. frame-level carving of H.264/H.265 streams in what is left.

mod apfs;
mod avi;
mod avimux;
mod btrfs;
mod codec;
mod container;
mod dhav;
mod ext4;
mod fs;
mod gui;
mod hfsplus;
mod io;
mod jdr;
mod jfs;
mod mixcam;
mod mj2k;
mod mjpeg;
mod mp4;
mod mp4fix;
mod mpeg12;
mod mpeg4v;
mod multi;
mod ntfs;
mod osd;
mod preview;
mod progress;
mod ranges;
mod recorder;
mod reindex;
mod reiser;
mod report;
mod session;
mod stream;
mod xfs;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use codec::Codec;
use io::{FsKind, Source, Volume};
use ranges::Ranges;
use report::Recovered;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(
    version,
    about = "Recover deleted video from dashcam SD cards and CCTV disks (read-only)."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum CodecArg {
    Auto,
    H264,
    H265,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Scope {
    /// Free space when the file system is recognised, otherwise everything.
    Auto,
    /// Only clusters the file system marks as free.
    Free,
    /// The whole volume, including allocated clusters (for recorders that
    /// pre-allocate files and overwrite inside them).
    All,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum Vendor {
    /// Use a recorder format when the card's files show it (e.g. `*.jdr`).
    Auto,
    /// Always scan for G-NET `.jdr` chunks.
    Jdr,
    /// Always scan for Dahua DVR/NVR frames (DHAV).
    Dahua,
    /// Always scan for multi-channel dashcam samples (channel marker after
    /// each frame, see mixcam.rs).
    Mixed,
    /// Always scan for AVI chunks of several cameras (see avimux.rs).
    AviMulti,
    /// Generic carving only.
    None,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum FormatArg {
    Mp4,
    Avi,
}

#[derive(Clone, Copy, ValueEnum, PartialEq)]
enum GroupArg {
    /// All files in the output folder.
    None,
    /// CAM<n>/ sub-folders.
    Camera,
    /// YYYY-MM-DD/ sub-folders.
    Date,
    /// CAM<n>/YYYY-MM-DD/ sub-folders.
    CameraDate,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the local GUI (opens a browser page on 127.0.0.1).
    Gui {
        /// Port on 127.0.0.1 (0 picks a free one).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Only print the address; do not open a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Show partitions, file systems and deleted entries.
    Info { image: PathBuf },
    /// List every file (live and deleted) with size, times and on-disk extents, as CSV.
    List {
        image: PathBuf,
        /// Write CSV here instead of stdout.
        #[arg(short, long)]
        out: Option<PathBuf>,
    },
    /// Copy one file (live or deleted, by path as shown by `list`) out of the image.
    Extract {
        image: PathBuf,
        /// Path inside the image, e.g. /DCIM/REC0001.AVI
        path: String,
        #[arg(short, long)]
        out: PathBuf,
        /// Copy at most this many bytes from the start of the file.
        #[arg(long)]
        max_bytes: Option<u64>,
    },
    /// Copy a raw byte range of the source (image or disk) to a file, for
    /// examining an unknown recorder format. Reads only.
    Dump {
        image: PathBuf,
        /// Start, in bytes (0x… for hex). Rounded down to a 512-byte sector.
        #[arg(long, default_value = "0")]
        offset: String,
        /// Length with optional K/M/G suffix (binary units), e.g. 64M.
        #[arg(long, default_value = "64M")]
        len: String,
        #[arg(short, long)]
        out: PathBuf,
    },
    /// Write clips from a session saved with `recover --save-session`,
    /// without scanning the source again (recorder formats only).
    Export {
        session: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Source image or disk, if it moved since the session was saved.
        #[arg(long)]
        image: Option<PathBuf>,
        #[arg(long, default_value_t = 2000)]
        max_gap_ms: i64,
        #[arg(long, default_value_t = 1)]
        jdr_min_frames: usize,
        #[arg(long)]
        jdr_drop_without_key: bool,
        #[arg(long)]
        stats_only: bool,
        #[arg(long, value_enum, default_value_t = FormatArg::Mp4)]
        format: FormatArg,
        #[arg(long, value_enum, default_value_t = GroupArg::None)]
        group: GroupArg,
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        camera: Option<String>,
        #[arg(long, short)]
        quiet: bool,
        /// Leave the recorder's audio out of rebuilt clips.
        #[arg(long)]
        no_audio: bool,
    },
    /// Recover video into an output directory.
    Recover {
        image: PathBuf,
        #[arg(short, long)]
        out: PathBuf,
        /// Healthy recording from the same device; supplies SPS/PPS and frame rate.
        #[arg(short, long)]
        reference: Vec<PathBuf>,
        #[arg(long, value_enum, default_value_t = CodecArg::Auto)]
        codec: CodecArg,
        /// Override frame rate for re-wrapped streams.
        #[arg(long)]
        fps: Option<f64>,
        #[arg(long, value_enum, default_value_t = Scope::Auto)]
        scope: Scope,
        /// Recorder-specific format handling.
        #[arg(long, value_enum, default_value_t = Vendor::Auto)]
        vendor: Vendor,
        /// Largest time gap (ms) between frames still treated as one clip
        /// (recorder formats with timestamps).
        #[arg(long, default_value_t = 2000)]
        max_gap_ms: i64,
        /// Only count what recorder formats hold (per month in report.json); write no video.
        #[arg(long)]
        stats_only: bool,
        /// Discard recorder-format clips with fewer frames.
        #[arg(long, default_value_t = 1)]
        jdr_min_frames: usize,
        /// Drop recorder-format segments in which no key frame survived
        /// (by default they are kept, marked partial, with borrowed SPS/PPS).
        #[arg(long)]
        jdr_drop_without_key: bool,
        /// Container for clips rebuilt from recorder formats.
        #[arg(long, value_enum, default_value_t = FormatArg::Mp4)]
        format: FormatArg,
        /// Sub-folders for clips rebuilt from recorder formats.
        #[arg(long, value_enum, default_value_t = GroupArg::None)]
        group: GroupArg,
        /// Keep only recordings from this time on: YYYY-MM-DD or "YYYY-MM-DD hh:mm[:ss]"
        /// (recorder clock; applies to recorder formats with timestamps).
        #[arg(long)]
        from: Option<String>,
        /// Keep only recordings up to this time (same format as --from).
        #[arg(long)]
        to: Option<String>,
        /// Keep only these cameras, e.g. 1,3 or 1-2 (camera = recorder channel + 1).
        #[arg(long)]
        camera: Option<String>,
        /// No progress line.
        #[arg(long, short)]
        quiet: bool,
        /// Leave the recorder's audio out of rebuilt clips.
        #[arg(long)]
        no_audio: bool,
        /// Save what the scan found (positions only, no video) to this file,
        /// for `export` later without scanning again. Keep it off the source disk.
        #[arg(long)]
        save_session: Option<PathBuf>,
        /// Largest gap (KiB) between NAL runs still treated as one stream
        /// (interleaved audio, metadata).
        #[arg(long, default_value_t = 1024)]
        max_gap_kib: u64,
        /// Discard carved streams with fewer frames.
        #[arg(long, default_value_t = 10)]
        min_frames: usize,
        /// Keep frames before the first keyframe (not decodable on their own).
        #[arg(long)]
        keep_leading: bool,
        #[arg(long)]
        no_fs: bool,
        #[arg(long)]
        no_containers: bool,
        #[arg(long)]
        no_streams: bool,
        /// Skip the H.264/H.265 frame pass.
        #[arg(long)]
        no_h26x: bool,
        /// Skip the Motion-JPEG pass (one more full read of the source).
        #[arg(long)]
        no_mjpeg: bool,
        /// Skip the MPEG-4 Part 2 pass (one more full read of the source).
        #[arg(long)]
        no_mpeg4: bool,
        /// Skip the MPEG-1/2 search.
        #[arg(long)]
        no_mpeg12: bool,
        /// Skip the Motion JPEG 2000 search.
        #[arg(long)]
        no_mj2k: bool,
        /// Carve only this part of the source, in GB (10^9 bytes) from the
        /// start: e.g. 0-100, or 3500- for the rest of the disk.
        #[arg(long)]
        range_gb: Option<String>,
        /// Also copy out the video files that still exist in the file system
        /// (useful for cards Windows cannot open), under their own names.
        #[arg(long)]
        copy_live: bool,
        /// Scan only these volumes (partitions), numbered from 1 in the
        /// order `info` lists them: e.g. 2 or 1,3. Default: all.
        #[arg(long)]
        volume: Option<String>,
    },
}

/// Parses `A-B` / `A-` in GB into a byte range.
fn parse_range_gb(s: &str, len: u64) -> Result<(u64, u64)> {
    let (a, b) = s
        .split_once('-')
        .context("--range-gb expects START-END in GB, e.g. 0-100")?;
    let gb = |t: &str| -> Result<u64> {
        let v: f64 = t
            .trim()
            .parse()
            .with_context(|| format!("not a number: {t}"))?;
        anyhow::ensure!(v >= 0.0, "negative position");
        Ok((v * 1e9) as u64)
    };
    let a = gb(a)?.min(len);
    let b = if b.trim().is_empty() {
        len
    } else {
        gb(b)?.min(len)
    };
    anyhow::ensure!(a < b, "empty range {s}");
    // Whole sectors.
    Ok((a & !511, (b.div_ceil(512) * 512).min(len)))
}

/// Output and filter options for clips rebuilt from recorder formats.
struct ClipExtra {
    format: FormatArg,
    group: GroupArg,
    from: Option<String>,
    to: Option<String>,
    camera: Option<String>,
    quiet: bool,
    save_session: Option<PathBuf>,
    no_audio: bool,
    no_h26x: bool,
    no_mjpeg: bool,
    no_mpeg4: bool,
    no_mpeg12: bool,
    no_mj2k: bool,
    range_gb: Option<String>,
    volume: Option<String>,
    copy_live: bool,
}

fn clip_opts(
    x: &ClipExtra,
    max_gap_ms: i64,
    min_frames: usize,
    drop_without_key: bool,
    stats_only: bool,
) -> Result<jdr::ClipOpts> {
    let parse_t = |v: &Option<String>, end: bool| -> Result<Option<i64>> {
        match v {
            None => Ok(None),
            Some(t) => jdr::parse_time(t, end).map(Some).with_context(|| {
                format!("bad time {t:?}; use YYYY-MM-DD or \"YYYY-MM-DD hh:mm:ss\"")
            }),
        }
    };
    Ok(jdr::ClipOpts {
        max_gap_ms,
        min_frames,
        keep_without_key: !drop_without_key,
        dry_run: stats_only,
        format: match x.format {
            FormatArg::Mp4 => jdr::Format::Mp4,
            FormatArg::Avi => jdr::Format::Avi,
        },
        group: match x.group {
            GroupArg::None => jdr::Group::None,
            GroupArg::Camera => jdr::Group::Camera,
            GroupArg::Date => jdr::Group::Date,
            GroupArg::CameraDate => jdr::Group::CameraDate,
        },
        from_ms: parse_t(&x.from, false)?,
        to_ms: parse_t(&x.to, true)?,
        cameras: match &x.camera {
            None => vec![],
            Some(c) => jdr::parse_cameras(c)
                .with_context(|| format!("bad camera list {c:?}; use e.g. 1,3 or 1-2"))?,
        },
        audio: !x.no_audio,
    })
}

/// Exports clips from a saved session without scanning again.
fn export(
    session_path: &Path,
    image: Option<&Path>,
    out: &Path,
    o: &jdr::ClipOpts,
    quiet: bool,
) -> Result<()> {
    let ses = session::Session::load(session_path)?;
    let image = image
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&ses.source));
    let src = Source::open(&image)?;
    ses.check(&src)?;
    guard_output(&image, out)?;
    std::fs::create_dir_all(out).with_context(|| format!("cannot create {}", out.display()))?;
    progress::set_stop_file(out.join(".stop"));
    let mut items = vec![];
    let mut stats = jdr::Stats::new();
    let (mut discarded, mut older, mut total, mut broken) = (0, 0, 0, 0);
    for v in &ses.jdr {
        let mut chunks = Vec::with_capacity(v.chunks);
        let mut prog =
            progress::Progress::new("read", v.runs.iter().map(|r| r.1 - r.0).sum(), quiet);
        broken += jdr::walk(&src, &v.runs, &mut chunks, &mut prog)?;
        prog.finish();
        total += chunks.len();
        let (got, d, ol) = jdr::clips_with_pass_marks(
            &src,
            &chunks,
            out,
            items.len() + 1,
            o,
            &mut stats,
            &v.files,
        )?;
        discarded += d;
        older += ol;
        items.extend(got);
    }
    let mut dvr = serde_json::Value::Null;
    if !ses.dvr.is_empty() {
        progress::stage("read", ses.dvr.iter().map(|r| r.1 - r.0).sum(), quiet);
        let mut cov = Ranges::new();
        let mut st = dhav::Stats::default();
        let (chunks, older_frames) = dhav::scan(&src, &ses.dvr, &mut cov, &mut st)?;
        progress::end_stage();
        let mut by_month = jdr::Stats::new();
        let (mut got, d) = jdr::write_clips(&src, &chunks, out, items.len() + 1, o, &mut by_month)?;
        let mut old = 0;
        for r in got.iter_mut() {
            if older_frames.contains(&r.source_start) {
                old += 1;
                r.notes.push_str("; older footage: found after newer recording in the same 2 MiB area of the disk, i.e. left over where the recorder has since written");
            }
        }
        dvr = serde_json::json!({"dvr_frames": st, "dvr_clips_older_footage": old,
            "dvr_segments_discarded": d, "dvr_by_month": by_month});
        items.extend(got);
    }
    let summary = serde_json::json!({
        "source": image.display().to_string(), "source_size": src.len(),
        "session": session_path.display().to_string(), "dvr": dvr,
        "jdr_chunks": total, "jdr_runs_not_matching_session": broken,
        "jdr_clips_from_earlier_pass": older, "jdr_segments_discarded": discarded,
        "jdr_by_month": stats,
        "stopped_early": progress::stopped(),
        "unreadable_sectors": src.bad_sectors(),
        "tool": format!("videorec {}", env!("CARGO_PKG_VERSION")),
    });
    std::fs::write(
        out.join("report.json"),
        serde_json::to_string_pretty(&serde_json::json!({"summary": summary, "items": items}))?,
    )?;
    report::write_csv(&out.join("report.csv"), &items)?;
    println!(
        "{} items; report: {}",
        items.len(),
        out.join("report.json").display()
    );
    Ok(())
}

fn parse_size(s: &str) -> Result<u64> {
    let t = s.trim();
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return Ok(u64::from_str_radix(h, 16)?);
    }
    let (num, mul) = match t.chars().last().map(|c| c.to_ascii_uppercase()) {
        Some('K') => (&t[..t.len() - 1], 1u64 << 10),
        Some('M') => (&t[..t.len() - 1], 1 << 20),
        Some('G') => (&t[..t.len() - 1], 1 << 30),
        _ => (t, 1),
    };
    Ok(num
        .trim()
        .parse::<u64>()
        .with_context(|| format!("not a size: {s}"))?
        * mul)
}

fn dump(image: &Path, offset: &str, len: &str, out: &Path) -> Result<()> {
    let src = Source::open(image)?;
    guard_output(image, out.parent().unwrap_or(Path::new(".")))?;
    let start = parse_size(offset)? & !511;
    let len = parse_size(len)?.min(4 << 30);
    let end = (start + len).min(src.len());
    anyhow::ensure!(start < end, "offset is past the end ({} bytes)", src.len());
    copy_range(&src, start, end, out)?;
    println!(
        "{} bytes from {start:#x} written to {} (sha256 {})",
        end - start,
        out.display(),
        report::sha256_file(out)?
    );
    Ok(())
}

/// Refuses to write recovered files onto the physical disk being recovered:
/// new files would overwrite the deleted data we are trying to read.
fn guard_output(image: &Path, out: &Path) -> Result<()> {
    let Some(n) = io::device_number(image).filter(|_| io::is_device_path(image)) else {
        return Ok(());
    };
    let s = out.to_string_lossy();
    let letter = s
        .chars()
        .next()
        .filter(|c| c.is_ascii_alphabetic() && s[1..].starts_with(':'));
    match letter {
        Some(c) if io::disk_of_letter(c.to_ascii_uppercase()) == Some(n) => anyhow::bail!(
            "저장 위치 {}가 복구 대상 디스크 {n}에 있습니다. 덮어쓰기를 막기 위해 다른 디스크를 고르세요",
            out.display()
        ),
        None if !out.is_absolute() && cfg!(windows) => {
            let cwd = std::env::current_dir()?;
            guard_output(image, &cwd.join(out))
        }
        _ => Ok(()),
    }
}

fn volumes(src: &Source) -> Result<Vec<Volume>> {
    let mut v = io::find_volumes(src)?;
    if v.is_empty() {
        v.push(Volume {
            offset: 0,
            length: src.len(),
            kind: FsKind::Unknown,
        });
        return Ok(v);
    }
    // Space the partition table does not cover (before, between and after
    // the partitions) is scanned too, as volumes without a file system:
    // recorders often keep their data outside any partition. Listed after
    // the partitions so that their numbers stay the same.
    let mut used: Vec<(u64, u64)> = v.iter().map(|x| (x.offset, x.offset + x.length)).collect();
    used.sort();
    let mut pos = 0u64;
    for (a, b) in used.into_iter().chain([(src.len(), src.len())]) {
        if a > pos && a - pos >= 1 << 20 {
            let mut boot = [0u8; 512];
            let kind = match src.read_exact_at(pos, &mut boot) {
                Ok(()) if pos > 0 => io::detect_at(src, pos, &boot),
                _ => FsKind::Unknown,
            };
            v.push(Volume {
                offset: pos,
                length: a - pos,
                kind,
            });
        }
        pos = pos.max(b);
    }
    Ok(v)
}

/// File names that are copied by `--copy-live`.
fn is_video_name(path: &str) -> bool {
    let p = path.to_ascii_lowercase();
    [
        ".mp4", ".avi", ".mov", ".m4v", ".mkv", ".ts", ".mpg", ".mpeg", ".3gp", ".264", ".265",
        ".h264", ".h265", ".dav", ".asf", ".wmv",
    ]
    .iter()
    .any(|e| p.ends_with(e))
}

/// Writes the given byte ranges of the source, in order, to `path`.
fn copy_extents(src: &Source, extents: &[(u64, u64)], path: &Path) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut buf = vec![0u8; 4 << 20];
    for &(a, b) in extents {
        let mut p = a;
        while p < b {
            let n = src.read_at(p, &mut buf[..((b - p) as usize).min(4 << 20)])?;
            if n == 0 {
                break;
            }
            f.write_all(&buf[..n])?;
            p += n as u64;
        }
    }
    f.flush()?;
    Ok(())
}

pub(crate) fn copy_range(src: &Source, start: u64, end: u64, path: &Path) -> Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut p = start;
    let mut buf = vec![0u8; 4 << 20];
    while p < end {
        let n = buf.len().min((end - p) as usize);
        let got = src.read_at(p, &mut buf[..n])?;
        if got == 0 {
            break;
        }
        f.write_all(&buf[..got])?;
        p += got as u64;
    }
    f.flush()?;
    Ok(())
}

/// True when `[from, end of src)` is empty or a chain of boxes with
/// printable types that ends exactly at the last byte.
fn tail_is_boxes(src: &Source, mut from: u64) -> Result<bool> {
    let len = src.len();
    let mut hdr = [0u8; 8];
    let mut n = 0;
    while from < len {
        if from + 8 > len || src.read_at(from, &mut hdr)? < 8 {
            return Ok(false);
        }
        let size = io::be32(&hdr, 0) as u64;
        let printable = hdr[4..].iter().all(|c| c.is_ascii_graphic() || *c == b' ');
        n += 1;
        if size < 8 || !printable || from + size > len || n > 64 {
            return Ok(false);
        }
        from += size;
    }
    Ok(true)
}

/// Date and time written in a file name, as `YYYY-MM-DDThh:mm:ss`:
/// `YYYYMMDDhhmmss`, `YYYYMMDD?hhmmss` or `YYMMDD?hhmmss` (`?` one
/// separator), accepted only when every field is in range.
fn time_in_name(name: &str) -> Option<String> {
    let b = name.as_bytes();
    let run = |i: usize| b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    let num = |s: &[u8]| s.iter().fold(0u32, |a, c| a * 10 + (c - b'0') as u32);
    let make = |date: &[u8], time: &[u8]| {
        let (y, rest) = if date.len() == 8 {
            (num(&date[..4]), &date[4..])
        } else {
            (2000 + num(&date[..2]), &date[2..])
        };
        let (mo, d) = (num(&rest[..2]), num(&rest[2..4]));
        let (h, mi, sec) = (num(&time[..2]), num(&time[2..4]), num(&time[4..6]));
        ((2000..2100).contains(&y)
            && (1..=12).contains(&mo)
            && (1..=31).contains(&d)
            && h < 24
            && mi < 60
            && sec < 60)
            .then(|| format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{sec:02}"))
    };
    let mut i = 0;
    while i < b.len() {
        let n = run(i);
        if n == 0 {
            i += 1;
            continue;
        }
        let got = if n == 14 {
            make(&b[i..i + 8], &b[i + 8..i + 14])
        } else if (n == 8 || n == 6) && i + n + 7 <= b.len() && run(i + n + 1) == 6 {
            make(&b[i..i + n], &b[i + n + 1..i + n + 7])
        } else {
            None
        };
        if got.is_some() {
            return got;
        }
        i += n;
    }
    None
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn info(image: &Path) -> Result<()> {
    let src = Source::open(image)?;
    println!("source: {} ({} bytes)", image.display(), src.len());
    for h in recorder::detect(&src)? {
        println!(
            "recorder disk: {} ({:?} at {:#x}; source: {}). Its file system is not parsed yet; `recover` finds the video by frame carving.",
            h.system, h.signature, h.offset, h.source
        );
    }
    for v in volumes(&src)? {
        println!("volume @ {:#x}, {} bytes, {:?}", v.offset, v.length, v.kind);
        if let Some(fsi) = fs::analyze(&src, &v)? {
            println!(
                "  cluster {} bytes, {} clusters, {} live files, {} deleted entries, {} bytes allocated",
                fsi.cluster_size,
                fsi.cluster_count,
                fsi.live_files,
                fsi.deleted.len(),
                fsi.allocated.total()
            );
            for d in &fsi.deleted {
                println!(
                    "  deleted: {} ({} bytes, {}, {:?})",
                    d.path, d.size, d.method, d.modified
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn recover(
    image: &Path,
    out: &Path,
    references: &[PathBuf],
    codec_arg: CodecArg,
    fps: Option<f64>,
    scope: Scope,
    vendor: Vendor,
    max_gap_ms: i64,
    stats_only: bool,
    jdr_min_frames: usize,
    jdr_drop_without_key: bool,
    clip_extra: ClipExtra,
    max_gap_kib: u64,
    min_frames: usize,
    keep_leading: bool,
    no_fs: bool,
    no_containers: bool,
    no_streams: bool,
) -> Result<()> {
    let src = Source::open(image)?;
    guard_output(image, out)?;
    std::fs::create_dir_all(out).with_context(|| format!("cannot create {}", out.display()))?;
    // A report left by an earlier run into the same folder would describe
    // that run if this one does not finish: keep it under another name.
    for f in ["report.json", "report.csv", "videorec_error.txt"] {
        let p = out.join(f);
        if p.exists() {
            std::fs::rename(&p, out.join(format!("previous_{f}"))).ok();
        }
    }
    progress::set_stop_file(out.join(".stop"));
    let mut items: Vec<Recovered> = vec![];
    let mut configs = vec![];
    for r in references {
        match mp4::read_reference(r)? {
            Some(c) => configs.push(c),
            None => eprintln!(
                "warning: no H.264/H.265 track found in reference {}",
                r.display()
            ),
        }
    }
    let mut covered = Ranges::new();
    let mut hints = vec![];
    let mut regions: Vec<(u64, u64)> = vec![];
    let mut summary = serde_json::Map::new();
    let mut vol_info = vec![];
    let mut index_vols: Vec<reindex::Vol> = vec![];
    // (start, end, offset of start within the file, path) of live files.
    let mut live_map: Vec<(u64, u64, u64, String)> = vec![];
    let mut live_times: std::collections::HashMap<String, (Option<String>, Option<String>)> =
        Default::default();
    // Volumes to scan for `.jdr` chunks, and the data start of each live `.jdr` file.
    let mut jdr_vols: Vec<(u64, u64)> = vec![];
    let mut jdr_files: Vec<(u64, u64)> = vec![];

    let only: Option<Vec<usize>> = match &clip_extra.volume {
        Some(s) => Some(
            s.split(',')
                .map(|x| x.trim().parse::<usize>())
                .collect::<std::result::Result<_, _>>()
                .map_err(|_| anyhow::anyhow!("--volume takes numbers such as 2 or 1,3"))?,
        ),
        None => None,
    };
    progress::show_fs(!clip_extra.quiet);
    let mut live_copies: Vec<fs::DeletedFile> = vec![];
    // Starts of live video files: looked at to recognise the dashcam layout
    // of mixcam.rs.
    let mut live_video_starts: Vec<u64> = vec![];
    let mut live_config_files = 0usize;
    let all_volumes = volumes(&src)?;
    if let Some(o) = &only
        && let Some(bad) = o.iter().find(|&&n| n == 0 || n > all_volumes.len())
    {
        anyhow::bail!(
            "--volume {bad}: the source has {} volume(s)",
            all_volumes.len()
        );
    }
    for (vi, v) in all_volumes.into_iter().enumerate() {
        if only.as_ref().is_some_and(|o| !o.contains(&(vi + 1))) {
            vol_info.push(serde_json::json!({
                "offset": v.offset, "length": v.length, "fs": format!("{:?}", v.kind),
                "skipped": true,
            }));
            continue;
        }
        let fsi = if no_fs {
            None
        } else {
            fs::analyze(&src, &v).unwrap_or_else(|e| {
                eprintln!("warning: {e}");
                None
            })
        };
        let vend = v.offset + v.length;
        if let Some(f) = &fsi {
            let mut allocated = f.allocated.clone();
            allocated.normalize();
            index_vols.push(reindex::Vol {
                start: v.offset,
                end: vend,
                cluster: f.cluster_size,
                allocated,
            });
        }
        vol_info.push(serde_json::json!({
            "offset": v.offset, "length": v.length, "fs": format!("{:?}", v.kind),
            "deleted_entries": fsi.as_ref().map(|f| f.deleted.len()),
            "live_files": fsi.as_ref().map(|f| f.live_files),
        }));
        match (&fsi, scope) {
            (Some(f), Scope::Auto | Scope::Free) => {
                regions.extend(f.allocated.gaps(v.offset, vend))
            }
            (None, Scope::Free) => eprintln!(
                "warning: volume @ {:#x} has no recognised file system; skipped (--scope free)",
                v.offset
            ),
            _ => regions.push((v.offset, vend)),
        }
        let has_jdr = fsi.as_ref().is_some_and(|f| {
            f.live
                .iter()
                .chain(&f.deleted)
                .any(|x| x.path.to_ascii_lowercase().ends_with(".jdr"))
        });
        if vendor == Vendor::Jdr || (vendor == Vendor::Auto && has_jdr) {
            jdr_vols.push((v.offset, vend));
        }
        let Some(fsi) = fsi else { continue };
        for f in &fsi.live {
            if f.path.to_ascii_lowercase().ends_with(".jdr")
                && let (Some(&(a, _)), Some(&(_, b))) = (f.extents.first(), f.extents.last())
            {
                jdr_files.push((a, b));
            }
            let mut base = 0u64;
            for &(a, b) in &f.extents {
                live_map.push((a, b, base, f.path.clone()));
                base += b - a;
            }
            live_times.insert(f.path.clone(), (f.modified.clone(), f.created.clone()));
            // Decoder settings kept in live recordings of the same device
            // serve deleted ones whose own header is gone. `.lrf` is the
            // low-resolution copy some cameras write beside each recording.
            if (is_video_name(&f.path) || f.path.to_ascii_lowercase().ends_with(".lrf"))
                && live_config_files < 400
            {
                live_config_files += 1;
                const SPAN: u64 = 8 << 20;
                let mut spots = vec![];
                if let Some(&(a, b)) = f.extents.first() {
                    spots.push((a, b.min(a + SPAN)));
                }
                if let Some(&(a, b)) = f.extents.last() {
                    spots.push((a.max(b.saturating_sub(SPAN)), b));
                }
                spots.dedup();
                // A file in one piece can be read as a container, which
                // also gives the frame rate.
                if let [(a, b)] = f.extents[..]
                    && let Ok(Some(c)) = container::check_mp4(&src, a, b)
                    && let Some(mut cf) = c.config
                    && !configs.iter().any(|x| x.key() == cf.key())
                {
                    cf.origin = format!("live file {} ({})", f.path, cf.origin);
                    configs.push(cf);
                }
                for (a, b) in spots {
                    if b <= a {
                        continue;
                    }
                    let before = configs.len();
                    if let Ok(buf) = src.read_vec(a, (b - a) as usize) {
                        container::configs_in(&buf, buf.len(), a, &mut configs);
                    }
                    for c in &mut configs[before..] {
                        c.origin = format!("live file {} ({})", f.path, c.origin);
                    }
                }
            }
            if live_video_starts.len() < 16
                && is_video_name(&f.path)
                && let Some(&(a, _)) = f.extents.first()
            {
                live_video_starts.push(a);
            }
            // With the whole volume in scope the files that still exist are
            // taken from the file system as they are (name, sound, every
            // byte), instead of being found again frame by frame.
            if (clip_extra.copy_live || scope == Scope::All)
                && is_video_name(&f.path)
                && !f.extents.is_empty()
            {
                live_copies.push(f.clone());
            }
        }
        for d in &fsi.deleted {
            hints.push(stream::Hint {
                extents: d.extents.clone(),
                name: d.path.clone(),
                modified: d.modified.clone(),
                created: d.created.clone(),
            });
            let id = items.len() + 1;
            let mut rec = Recovered {
                id,
                kind: "fs_deleted_file".into(),
                name_hint: Some(d.path.clone()),
                modified: d.modified.clone(),
                created: d.created.clone(),
                ..Default::default()
            };
            if d.extents.is_empty() {
                rec.status = "damaged".into();
                rec.notes = format!("{}: data start already reused by another file", d.method);
                items.push(rec);
                continue;
            }
            let (s, e) = (d.extents[0].0, d.extents.last().unwrap().1);
            rec.source_start = s;
            rec.source_end = e;
            let name = sanitize(d.path.rsplit('/').next().unwrap_or("file"));
            let single = d.extents.len() == 1;
            let check = if single {
                match container::check_mp4(&src, s, e)? {
                    Some(c) => Some(c),
                    None => container::check_avi(&src, s, e)?,
                }
            } else {
                None
            };
            if let Some(cf) = check.as_ref().and_then(|c| c.config.clone()) {
                match configs
                    .iter_mut()
                    .find(|x: &&mut mp4::VideoConfig| x.key() == cf.key())
                {
                    Some(x) => {
                        if x.fps.is_none() {
                            x.fps = cf.fps;
                        }
                    }
                    None => configs.push(cf),
                }
            }
            match check {
                Some(c) if c.intact && c.end == e => {
                    let path = out.join(format!("fs_{id:05}_{name}"));
                    copy_range(&src, s, e, &path)?;
                    covered.add(s, e);
                    rec.output = path.file_name().unwrap().to_string_lossy().into();
                    rec.status = "ok".into();
                    rec.notes = format!("{}; container structure verified", d.method);
                }
                Some(c) => {
                    rec.status = "damaged".into();
                    rec.notes = format!(
                        "{}; {} — left to frame carving",
                        d.method,
                        if c.note.is_empty() {
                            "size mismatch".into()
                        } else {
                            c.note
                        }
                    );
                }
                None if !single => {
                    // Clusters skipped around allocated ones; copy but cannot verify.
                    let path = out.join(format!("fs_{id:05}_{name}"));
                    let mut f = std::fs::File::create(&path)?;
                    let mut buf = vec![0u8; 4 << 20];
                    for &(a, b) in &d.extents {
                        let mut p = a;
                        while p < b {
                            let n = src.read_at(p, &mut buf[..((b - p) as usize).min(4 << 20)])?;
                            if n == 0 {
                                break;
                            }
                            f.write_all(&buf[..n])?;
                            p += n as u64;
                        }
                    }
                    drop(f);
                    rec.output = path.file_name().unwrap().to_string_lossy().into();
                    // The pieces put together: is the result a sound file?
                    let whole = Source::open(&path)?;
                    let sound = match container::check_mp4(&whole, 0, whole.len())? {
                        Some(c) => c.intact && c.end == whole.len(),
                        None => container::check_avi(&whole, 0, whole.len())?
                            .is_some_and(|c| c.intact && c.end == whole.len()),
                    };
                    if sound {
                        for &(a, b) in &d.extents {
                            covered.add(a, b);
                        }
                        rec.status = "ok".into();
                        rec.notes = format!(
                            "{} ({} extents); container structure verified",
                            d.method,
                            d.extents.len()
                        );
                    } else {
                        rec.status = "partial".into();
                        rec.notes =
                            format!("{} ({} extents); not verified", d.method, d.extents.len());
                    }
                }
                None => {
                    rec.status = "damaged".into();
                    rec.notes = format!(
                        "{}; no MP4/AVI header at the recorded start — overwritten or not a video",
                        d.method
                    );
                }
            }
            if !rec.output.is_empty() {
                let p = out.join(&rec.output);
                rec.size = std::fs::metadata(&p)?.len();
                rec.sha256 = report::sha256_file(&p)?;
            }
            items.push(rec);
        }
    }
    covered.normalize();

    // Stage 1b: recorder chunk formats, scanned over the whole volume because
    // the recorder overwrites inside pre-allocated files.
    let mut jdr_discarded = 0usize;
    let mut jdr_chunks_total = 0usize;
    let mut jdr_older = 0usize;
    let mut jdr_stats = jdr::Stats::new();
    let clip_opts = clip_opts(
        &clip_extra,
        max_gap_ms,
        jdr_min_frames,
        jdr_drop_without_key,
        stats_only,
    )?;
    let (no_containers, no_streams) = (no_containers || stats_only, no_streams || stats_only);
    let mut session_vols = vec![];
    for &(a, b) in &jdr_vols {
        let mut chunks = vec![];
        let mut cov = Ranges::new();
        let gaps = covered.gaps(a, b);
        let mut prog = progress::Progress::new(
            "scan",
            gaps.iter().map(|g| g.1 - g.0).sum(),
            clip_extra.quiet,
        );
        for (s, e) in gaps {
            jdr::scan(&src, s, e, &mut chunks, &mut cov, &mut prog)?;
        }
        prog.finish();
        jdr_chunks_total += chunks.len();
        let (got, d, older) = jdr::clips_with_pass_marks(
            &src,
            &chunks,
            out,
            items.len() + 1,
            &clip_opts,
            &mut jdr_stats,
            &jdr_files,
        )?;
        jdr_discarded += d;
        jdr_older += older;
        cov.normalize();
        session_vols.push(session::JdrVolume {
            offset: a,
            end: b,
            runs: cov.iter().collect(),
            files: jdr_files.clone(),
            chunks: chunks.len(),
        });
        items.extend(got);
        for (s, e) in cov.iter() {
            covered.add(s, e);
        }
    }
    covered.normalize();
    if !jdr_vols.is_empty() {
        summary.insert("jdr_chunks".into(), jdr_chunks_total.into());
        summary.insert("jdr_clips_from_earlier_pass".into(), jdr_older.into());
        summary.insert("jdr_segments_discarded".into(), jdr_discarded.into());
        summary.insert("jdr_by_month".into(), serde_json::to_value(&jdr_stats)?);
    }

    if !live_copies.is_empty() {
        let need: u64 = live_copies.iter().map(|f| f.size).sum();
        if let Some(free) = io::free_space(out)
            && free < need
            && !clip_extra.copy_live
        {
            eprintln!(
                "warning: existing video files not copied: {:.1} GB needed for {} files, {:.1} GB free on the output drive",
                need as f64 / 1e9,
                live_copies.len(),
                free as f64 / 1e9
            );
            live_copies.clear();
        } else if let Some(free) = io::free_space(out)
            && free < need
        {
            anyhow::bail!(
                "--copy-live needs {:.1} GB for {} files, but the output drive has {:.1} GB free",
                need as f64 / 1e9,
                live_copies.len(),
                free as f64 / 1e9
            );
        }
        if !live_copies.is_empty() {
            progress::stage("copy", need, clip_extra.quiet);
        }
        for f in &live_copies {
            if progress::stopped() {
                break;
            }
            let id = items.len() + 1;
            let mut parts = f.path.rsplit('/');
            let (name, dir) = (parts.next().unwrap_or("file"), parts.next().unwrap_or(""));
            let flat = if dir.is_empty() {
                sanitize(name)
            } else {
                sanitize(&format!("{dir}_{name}"))
            };
            let path = out.join(format!("live_{id:05}_{flat}"));
            copy_extents(&src, &f.extents, &path)?;
            progress::advance(f.size);
            let whole = Source::open(&path)?;
            let mut length = None;
            // Recorders append their own boxes (GPS, sensor data) after the
            // index: a clean chain of boxes up to the last byte is accepted.
            let sound = match container::check_mp4(&whole, 0, whole.len())? {
                Some(c) => {
                    length = c.duration_s;
                    c.intact && tail_is_boxes(&whole, c.end)?
                }
                None => container::check_avi(&whole, 0, whole.len())?
                    .is_some_and(|c| c.intact && c.end == whole.len()),
            };
            drop(whole);
            let mut dims = None;
            if sound {
                // Nothing older can hide inside a file that is a complete
                // container from its first byte to its last.
                for &(a, b) in &f.extents {
                    covered.add(a, b);
                }
                if let Ok(Some(cf)) = mp4::read_reference(&path) {
                    dims = cf.sps_info().map(|i| (i.width, i.height));
                    match configs.iter_mut().find(|x| x.key() == cf.key()) {
                        Some(x) => {
                            if x.fps.is_none() {
                                x.fps = cf.fps;
                            }
                        }
                        None => {
                            let mut cf = cf;
                            cf.origin = format!("live file {}", f.path);
                            configs.push(cf);
                        }
                    }
                }
            }
            items.push(Recovered {
                id,
                kind: "fs_live_file".into(),
                output: path.file_name().unwrap().to_string_lossy().into(),
                size: std::fs::metadata(&path)?.len(),
                sha256: report::sha256_file(&path)?,
                source_start: f.extents[0].0,
                source_end: f.extents.last().unwrap().1,
                pieces: Some(f.extents.len()),
                name_hint: Some(f.path.clone()),
                live_file: Some(f.path.clone()),
                live_file_offset: Some(0),
                duration_s: length,
                width: dims.map(|d| d.0),
                height: dims.map(|d| d.1),
                modified: f.modified.clone(),
                created: f.created.clone(),
                status: if sound { "ok" } else { "partial" }.into(),
                notes: if sound {
                    "existing file copied from the file system; container structure verified".into()
                } else {
                    "existing file copied from the file system; structure not verified".into()
                },
                ..Default::default()
            });
        }
        summary.insert("live_files_copied".into(), live_copies.len().into());
        covered.normalize();
    }

    if let Some(r) = &clip_extra.range_gb {
        let (a, b) = parse_range_gb(r, src.len())?;
        regions = regions
            .iter()
            .filter_map(|&(s, e)| (s.max(a) < e.min(b)).then_some((s.max(a), e.min(b))))
            .collect();
        summary.insert("carve_range".into(), serde_json::json!([a, b]));
    }

    // Dahua DVR/NVR frames: camera and time in every frame header.
    let mut session_dvr: Vec<(u64, u64)> = vec![];
    let dahua_disk = recorder::detect(&src)?
        .iter()
        .any(|h| h.system.starts_with("Dahua"));
    if vendor == Vendor::Dahua || (vendor == Vendor::Auto && dahua_disk) {
        let gaps: Vec<(u64, u64)> = regions
            .iter()
            .flat_map(|&(a, b)| covered.clone().gaps(a, b))
            .collect();
        progress::stage(
            "dvr",
            gaps.iter().map(|g| g.1 - g.0).sum(),
            clip_extra.quiet,
        );
        let mut cov = Ranges::new();
        let mut st = dhav::Stats::default();
        let (chunks, older_frames) = dhav::scan(&src, &gaps, &mut cov, &mut st)?;
        // Writing the clips reads every frame again: shown as its own stage.
        progress::stage(
            "save",
            chunks.iter().map(|c| c.size as u64).sum(),
            clip_extra.quiet,
        );
        let mut by_month = jdr::Stats::new();
        let (mut got, discarded) = jdr::write_clips(
            &src,
            &chunks,
            out,
            items.len() + 1,
            &clip_opts,
            &mut by_month,
        )?;
        progress::end_stage();
        let mut older = 0;
        for r in got.iter_mut() {
            if older_frames.contains(&r.source_start) {
                older += 1;
                r.notes.push_str("; older footage: found after newer recording in the same 2 MiB area of the disk, i.e. left over where the recorder has since written");
            }
        }
        summary.insert("dvr_frames".into(), serde_json::to_value(&st)?);
        summary.insert("dvr_clips_older_footage".into(), older.into());
        summary.insert("dvr_segments_discarded".into(), discarded.into());
        summary.insert("dvr_by_month".into(), serde_json::to_value(&by_month)?);
        items.extend(got);
        cov.normalize();
        session_dvr = cov.iter().collect();
        for (s, e) in cov.iter() {
            covered.add(s, e);
        }
        covered.normalize();
    }
    // AVI chunks of dashcams with several cameras: split by stream number.
    if vendor == Vendor::AviMulti
        || (vendor == Vendor::Auto && avimux::detect(&src, &live_video_starts, &regions)?)
    {
        let gaps: Vec<(u64, u64)> = regions
            .iter()
            .flat_map(|&(a, b)| covered.clone().gaps(a, b))
            .collect();
        progress::stage(
            "avi",
            gaps.iter().map(|g| g.1 - g.0).sum(),
            clip_extra.quiet,
        );
        let mut cov = Ranges::new();
        let mut st = avimux::Stats::default();
        let chunks = avimux::scan(&src, &gaps, &mut cov, &mut st)?;
        // Writing the clips reads every frame again: shown as its own stage.
        progress::stage(
            "save",
            chunks.iter().map(|c| c.size as u64).sum(),
            clip_extra.quiet,
        );
        let mut by_month = jdr::Stats::new();
        let (got, discarded) = jdr::write_clips(
            &src,
            &chunks,
            out,
            items.len() + 1,
            &clip_opts,
            &mut by_month,
        )?;
        progress::end_stage();
        summary.insert("avi_chunks".into(), serde_json::to_value(&st)?);
        summary.insert("avi_segments_discarded".into(), discarded.into());
        items.extend(got);
        cov.normalize();
        for (s, e) in cov.iter() {
            covered.add(s, e);
        }
        covered.normalize();
    }

    // Multi-channel dashcam samples: camera after every frame, time in the
    // text samples between them.
    if vendor == Vendor::Mixed
        || (vendor == Vendor::Auto && mixcam::detect(&src, &live_video_starts, &regions)?)
    {
        let gaps: Vec<(u64, u64)> = regions
            .iter()
            .flat_map(|&(a, b)| covered.clone().gaps(a, b))
            .collect();
        progress::stage(
            "mix",
            gaps.iter().map(|g| g.1 - g.0).sum(),
            clip_extra.quiet,
        );
        let mut cov = Ranges::new();
        let mut st = mixcam::Stats::default();
        let chunks = mixcam::scan(
            &src,
            &gaps,
            &mut cov,
            clip_opts.keep_without_key,
            &mut st,
        )?;
        // Writing the clips reads every frame again: shown as its own stage.
        progress::stage(
            "save",
            chunks.iter().map(|c| c.size as u64).sum(),
            clip_extra.quiet,
        );
        let mut by_month = jdr::Stats::new();
        let (got, discarded) = jdr::write_clips(
            &src,
            &chunks,
            out,
            items.len() + 1,
            &clip_opts,
            &mut by_month,
        )?;
        progress::end_stage();
        summary.insert("mix_frames".into(), serde_json::to_value(&st)?);
        summary.insert("mix_segments_discarded".into(), discarded.into());
        summary.insert("mix_by_month".into(), serde_json::to_value(&by_month)?);
        items.extend(got);
        cov.normalize();
        for (s, e) in cov.iter() {
            covered.add(s, e);
        }
        covered.normalize();
    }
    if let Some(p) = &clip_extra.save_session {
        session::Session::new(&src, image, session_vols, session_dvr)?.save(p)?;
        eprintln!("session saved: {}", p.display());
    }

    // Stages 2 and 3 in one read: intact containers, H.264/H.265 streams,
    // Motion-JPEG and MPEG-4 Part 2 in what is not yet covered (multi.rs).
    let opts = stream::Options {
        codecs: match codec_arg {
            CodecArg::Auto => vec![Codec::H264, Codec::H265],
            CodecArg::H264 => vec![Codec::H264],
            CodecArg::H265 => vec![Codec::H265],
        },
        fps,
        max_gap: max_gap_kib * 1024,
        min_frames,
        keep_leading,
    };
    let mut want = multi::Want {
        containers: !no_containers,
        h26x: !no_streams && !clip_extra.no_h26x,
        mjpeg: !no_streams && !clip_extra.no_mjpeg,
        mpeg4: !no_streams && !clip_extra.no_mpeg4,
        mpeg12: !no_streams && !clip_extra.no_mpeg12,
        mj2k: !no_streams && !clip_extra.no_mj2k,
    };
    let mut damaged_containers = 0usize;
    let mut salvaged_containers = 0usize;
    let (mut discarded, mut chains_without_params) = (0, 0);
    let mut chains_at: Vec<serde_json::Value> = vec![];
    use std::sync::atomic::Ordering::Relaxed;
    container::SEEN.store(0, Relaxed);
    container::INDEXES.lock().unwrap().clear();
    stream::FRAME_SIZES.lock().unwrap().clear();
    container::BLANK.store(0, Relaxed);
    let mut blank: Option<(u64, u64)> = None;
    let (mut mjpeg_runs_small, mut mpeg4_runs_small, mut mpeg12_runs_small) = (0, 0, 0);
    let mut mj2k_runs_small = 0;
    let mut read_passes = 0;
    let read_before = src.bytes_read();
    let cache_mib = std::env::var("VIDEOREC_CACHE_MB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(512);
    while want.containers || want.h26x || want.mjpeg || want.mpeg4 || want.mpeg12 || want.mj2k {
        src.set_block_cache(cache_mib);
        let claimed: Vec<(u64, u64)> = items
            .iter()
            .map(|i| (i.source_start, i.source_end))
            .collect();
        let params = multi::Params {
            src: &src,
            out,
            regions: &regions,
            opts: &opts,
            hints: &hints,
            ids: std::rc::Rc::new(std::cell::Cell::new(items.len() + 1)),
            quiet: clip_extra.quiet,
        };
        let got = multi::pass(&params, want, &mut covered, &claimed, &mut configs)?;
        src.set_block_cache(0);
        read_passes += 1;
        damaged_containers += got.damaged_containers;
        salvaged_containers += got.salvaged_containers;
        discarded += got.discarded_small;
        chains_without_params += got.chains_without_params;
        for (a, b, c, n) in &got.chains_without_params_at {
            if chains_at.len() < 200 {
                chains_at.push(serde_json::json!({
                    "start": a, "end": b, "codec": c, "units": n,
                }));
            }
        }
        if blank.is_none() {
            blank = Some((container::SEEN.load(Relaxed), container::BLANK.load(Relaxed)));
        }
        mjpeg_runs_small += got.mjpeg_small;
        mpeg4_runs_small += got.mpeg4_small;
        mpeg12_runs_small += got.mpeg12_small;
        mj2k_runs_small += got.mj2k_small;
        items.extend(got.items);
        if !got.redo || progress::stopped() {
            break;
        }
        // Parameter sets turned up after they were needed: the containers
        // are done, carve again knowing all of them.
        want.containers = false;
    }
    summary.insert("read_passes".into(), read_passes.into());
    summary.insert("mj2k_runs_below_min_frames".into(), mj2k_runs_small.into());
    summary.insert(
        "mpeg12_runs_below_min_frames".into(),
        mpeg12_runs_small.into(),
    );
    summary.insert("containers_kept_in_part".into(), salvaged_containers.into());
    summary.insert(
        "carving_bytes_read".into(),
        (src.bytes_read() - read_before).into(),
    );

    // Deleted recordings whose index survived: a carved stream whose frame
    // sizes run along an index's size table is that recording, from the
    // frame where the run begins.
    {
        let indexes = container::INDEXES.lock().unwrap();
        let sizes = stream::FRAME_SIZES.lock().unwrap();
        let mut at: std::collections::HashMap<[u32; 3], Vec<(usize, usize)>> = Default::default();
        for (k, ix) in indexes.iter().enumerate() {
            for (j, w) in ix.sizes.windows(3).enumerate() {
                at.entry([w[0], w[1], w[2]]).or_default().push((k, j));
            }
        }
        let mut matched = 0usize;
        for it in items.iter_mut().filter(|i| i.kind == "carved_stream") {
            let Some((_, s)) = sizes.iter().find(|x| x.0 == it.id) else {
                continue;
            };
            // Votes per (index, position of the stream's first frame in it).
            let mut votes: std::collections::HashMap<(usize, i64), usize> = Default::default();
            for (i, w) in s.windows(3).enumerate() {
                for &(k, j) in at.get(&[w[0], w[1], w[2]]).map_or(&[][..], |v| v) {
                    *votes.entry((k, j as i64 - i as i64)).or_default() += 1;
                }
            }
            let Some((&(k, shift), _)) = votes.iter().max_by_key(|x| *x.1) else {
                continue;
            };
            let ix = &indexes[k];
            let same = s
                .iter()
                .enumerate()
                .filter(|&(i, &v)| {
                    usize::try_from(i as i64 + shift)
                        .ok()
                        .and_then(|j| ix.sizes.get(j))
                        == Some(&v)
                })
                .count();
            if same < 8 || same * 2 < s.len() {
                continue;
            }
            matched += 1;
            let fps = ix.fps.filter(|f| (1.0..=240.0).contains(f)).unwrap_or(30.0);
            let note = match ix
                .time
                .as_ref()
                .and_then(|t| jdr::parse_time(t, false))
            {
                Some(t0) => {
                    let t = t0 + (shift.max(0) as f64 * 1000.0 / fps) as i64;
                    it.start_time = Some(jdr::format_time(t)[..19].to_string());
                    format!(
                        "time from the index of the deleted recording at {:#x} ({}), {same} of {} frame sizes agree from its frame {}",
                        ix.offset,
                        ix.time_from,
                        s.len(),
                        shift.max(0) + 1
                    )
                }
                None => format!(
                    "frames agree with the index of a deleted recording at {:#x} ({same} of {}), which holds no time",
                    ix.offset,
                    s.len()
                ),
            };
            if it.notes.contains("found in space once used by") {
                it.name_hint = None;
            }
            it.notes = it
                .notes
                .split("; ")
                .filter(|n| !n.starts_with("found in space once used by"))
                .chain([note.as_str()])
                .collect::<Vec<_>>()
                .join("; ");
        }
        // Whole recordings from the indexes themselves.
        let (rebuilt, tried, used) =
            reindex::rebuild(&src, &index_vols, &indexes, out, items.len() + 1)?;
        // Short streams carved out of clusters that now belong to a rebuilt
        // recording are the same frames again.
        let before = items.len();
        items.retain(|it| {
            let i = used.partition_point(|u| u.1 <= it.source_start);
            let dup = it.kind == "carved_stream"
                && used.get(i).is_some_and(|u| u.0 <= it.source_start);
            if dup {
                let _ = std::fs::remove_file(out.join(&it.output));
            }
            !dup
        });
        summary.insert(
            "streams_dropped_as_part_of_a_rebuilt_recording".into(),
            (before - items.len()).into(),
        );
        summary.insert("recordings_rebuilt_from_an_index".into(), rebuilt.len().into());
        summary.insert("indexes_with_a_located_end".into(), tried.into());
        items.extend(rebuilt);
        summary.insert("indexes_of_recordings_found".into(), indexes.len().into());
        summary.insert("streams_matched_to_an_index".into(), matched.into());
    }

    // Time drawn into the picture, when an ffmpeg program is at hand.
    if items
        .iter()
        .any(|i| i.kind == "carved_stream" && i.start_time.is_none())
    {
        match osd::find_ffmpeg() {
            Some(ff) => {
                let (read, learned) = osd::date_streams(&ff, out, &mut items);
                summary.insert("streams_dated_from_the_picture".into(), read.into());
                summary.insert("recordings_the_digits_were_learned_from".into(), learned.into());
            }
            None => {
                summary.insert("streams_dated_from_the_picture".into(), "no ffmpeg found".into());
            }
        }
    }

    live_map.sort_unstable_by_key(|x| x.0);
    for it in items.iter_mut() {
        let i = live_map.partition_point(|x| x.1 <= it.source_start);
        // A file copied from the file system already names itself.
        if let Some((a, _, base, p)) = live_map
            .get(i)
            .filter(|x| x.0 <= it.source_start && it.kind != "fs_live_file")
        {
            it.live_file = Some(p.clone());
            it.live_file_offset = Some(base + (it.source_start - a));
            // A piece found inside a file that still exists carries that
            // file's name and times, so it can be matched with the file.
            if it.name_hint.is_none() {
                it.name_hint = Some(p.clone());
            }
            if let Some((m, c)) = live_times.get(p) {
                if it.modified.is_none() {
                    it.modified = m.clone();
                }
                if it.created.is_none() {
                    it.created = c.clone();
                }
            }
            let base_name = p.rsplit('/').next().unwrap_or("");
            let stem = sanitize(base_name.rsplit_once('.').map_or(base_name, |x| x.0));
            let tail = format!("_{:012x}.", it.source_start);
            if it.kind.starts_with("carved_")
                && !it.output.is_empty()
                && !it.output.contains('/')
                && it.output.contains(&tail)
                && stem.chars().any(|c| c.is_alphanumeric())
            {
                let named = it.output.replace(&tail, &format!("_{stem}{}", tail));
                if std::fs::rename(out.join(&it.output), out.join(&named)).is_ok() {
                    it.output = named;
                }
            }
        }
        // Recorders put the start of the recording in the file name; the
        // file system only knows when the file was closed.
        if it.start_time.is_none()
            && !it.notes.contains("found in space once used by")
            && let Some(n) = it.live_file.as_ref().or(it.name_hint.as_ref())
        {
            it.start_time = time_in_name(n.rsplit('/').next().unwrap_or(""));
        }
        // File names begin with the date and time, so that a folder listing
        // sorts by recording time.
        let when = it
            .start_time
            .as_ref()
            .or(it.modified.as_ref())
            .or(it.created.as_ref());
        if let Some(w) = when
            && (it.kind.starts_with("carved_") || it.kind.starts_with("fs_"))
            && !it.output.is_empty()
            && w.len() >= 19
        {
            let stamp: String = w[..19]
                .chars()
                .filter_map(|c| match c {
                    '0'..='9' => Some(c),
                    'T' | ' ' => Some('_'),
                    _ => None,
                })
                .collect();
            let (dir, base) = match it.output.rsplit_once('/') {
                Some((d, b)) => (format!("{d}/"), b),
                None => (String::new(), it.output.as_str()),
            };
            let named = format!("{dir}{stamp}_{base}");
            if std::fs::rename(out.join(&it.output), out.join(&named)).is_ok() {
                it.output = named;
            }
        }
    }
    summary.insert(
        "items_inside_live_files".into(),
        items
            .iter()
            .filter(|i| i.live_file.is_some())
            .count()
            .into(),
    );
    summary.insert("source".into(), image.display().to_string().into());
    summary.insert("source_size".into(), src.len().into());
    summary.insert("volumes".into(), vol_info.into());
    summary.insert(
        "recorder_disk".into(),
        serde_json::to_value(recorder::detect(&src)?)?,
    );
    summary.insert(
        "scanned_bytes".into(),
        regions.iter().map(|r| r.1 - r.0).sum::<u64>().into(),
    );
    summary.insert(
        "configs".into(),
        configs
            .iter()
            .map(|c| {
                serde_json::json!({"codec": c.codec.name(), "origin": c.origin, "fps": c.fps,
            "width": c.sps_info().map(|i| i.width), "height": c.sps_info().map(|i| i.height)})
            })
            .collect::<Vec<_>>()
            .into(),
    );
    summary.insert(
        "damaged_containers_left_to_carving".into(),
        damaged_containers.into(),
    );
    summary.insert("small_fragments_discarded".into(), discarded.into());
    summary.insert("jpeg_runs_below_min_frames".into(), mjpeg_runs_small.into());
    summary.insert(
        "mpeg4_runs_below_min_frames".into(),
        mpeg4_runs_small.into(),
    );
    summary.insert(
        "video_chains_without_parameter_sets".into(),
        chains_without_params.into(),
    );
    summary.insert(
        "video_chains_without_parameter_sets_at".into(),
        chains_at.into(),
    );
    if let Some((seen, bl)) = blank.filter(|b| b.0 > 0) {
        summary.insert("carving_bytes_examined".into(), seen.into());
        summary.insert("carving_bytes_blank".into(), bl.into());
        println!(
            "blank (one repeated byte value) in the scanned area: {:.1}% of {:.1} GiB",
            bl as f64 * 100.0 / seen as f64,
            seen as f64 / (1u64 << 30) as f64
        );
    }
    progress::end_stage();
    summary.insert("unreadable_sectors".into(), src.bad_sectors().into());
    summary.insert("stopped_early".into(), progress::stopped().into());
    summary.insert(
        "tool".into(),
        format!("videorec {}", env!("CARGO_PKG_VERSION")).into(),
    );
    let report = serde_json::json!({"summary": summary, "items": items});
    std::fs::write(
        out.join("report.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    report::write_csv(&out.join("report.csv"), &items)?;

    if chains_without_params > 0 {
        eprintln!(
            "note: {chains_without_params} H.264/H.265 frame sequences were found but no SPS/PPS to decode them; \
             re-run with --reference <healthy file from the same device>"
        );
    }
    let ok = items.iter().filter(|i| i.status == "ok").count();
    let partial = items.iter().filter(|i| i.status == "partial").count();
    println!(
        "{} items ({} ok, {} partial, {} other); report: {}",
        items.len(),
        ok,
        partial,
        items.len() - ok - partial,
        out.join("report.json").display()
    );
    Ok(())
}

fn all_files(src: &Source) -> Result<Vec<(bool, fs::DeletedFile)>> {
    let mut v = vec![];
    for vol in volumes(src)? {
        if let Some(f) = fs::analyze(src, &vol)? {
            v.extend(f.live.into_iter().map(|x| (true, x)));
            v.extend(f.deleted.into_iter().map(|x| (false, x)));
        }
    }
    Ok(v)
}

fn list(image: &Path, out: Option<&Path>) -> Result<()> {
    let src = Source::open(image)?;
    let mut w: Box<dyn Write> = match out {
        Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(p)?)),
        None => Box::new(std::io::stdout().lock()),
    };
    writeln!(
        w,
        "state,path,size,modified,created,first_cluster,extents,first_offset,last_end,method"
    )?;
    for (live, f) in all_files(&src)? {
        let (a, b) = match (f.extents.first(), f.extents.last()) {
            (Some(a), Some(b)) => (format!("{:#x}", a.0), format!("{:#x}", b.1)),
            _ => (String::new(), String::new()),
        };
        writeln!(
            w,
            "{},\"{}\",{},{},{},{},{},{},{},{}",
            if live { "live" } else { "deleted" },
            f.path.replace('"', "\"\""),
            f.size,
            f.modified.unwrap_or_default(),
            f.created.unwrap_or_default(),
            f.first_cluster,
            f.extents.len(),
            a,
            b,
            f.method
        )?;
    }
    Ok(())
}

fn extract(image: &Path, path: &str, out: &Path, max_bytes: Option<u64>) -> Result<()> {
    let src = Source::open(image)?;
    let files = all_files(&src)?;
    let Some((_, f)) = files
        .iter()
        .find(|(_, f)| f.path.eq_ignore_ascii_case(path))
    else {
        anyhow::bail!("{path} not found; use `list` to see paths");
    };
    let mut left = max_bytes.unwrap_or(u64::MAX).min(f.size);
    let mut w = std::io::BufWriter::new(std::fs::File::create(out)?);
    for &(a, b) in &f.extents {
        if left == 0 {
            break;
        }
        let n = (b - a).min(left);
        let mut p = a;
        let mut buf = vec![0u8; 4 << 20];
        while p < a + n {
            let k = buf.len().min((a + n - p) as usize);
            let got = src.read_at(p, &mut buf[..k])?;
            if got == 0 {
                break;
            }
            w.write_all(&buf[..got])?;
            p += got as u64;
        }
        left -= n;
    }
    w.flush()?;
    println!("wrote {} ({} extents)", out.display(), f.extents.len());
    Ok(())
}

fn main() -> Result<()> {
    // Started with no arguments (e.g. double-clicked): open the GUI.
    if std::env::args_os().len() == 1 {
        return gui::run(0, true);
    }
    let cli = Cli::parse();
    let err_out = match &cli.cmd {
        Cmd::Export { out, .. } | Cmd::Recover { out, .. } => Some(out.clone()),
        _ => None,
    };
    let res = match cli.cmd {
        Cmd::Export {
            session,
            out,
            image,
            max_gap_ms,
            jdr_min_frames,
            jdr_drop_without_key,
            stats_only,
            format,
            group,
            from,
            to,
            camera,
            quiet,
            no_audio,
        } => {
            let x = ClipExtra {
                format,
                group,
                from,
                to,
                camera,
                quiet,
                save_session: None,
                no_audio,
                no_h26x: false,
                no_mjpeg: false,
                no_mpeg4: false,
                no_mpeg12: false,
                no_mj2k: false,
                range_gb: None,
                copy_live: false,
                volume: None,
            };
            let o = clip_opts(
                &x,
                max_gap_ms,
                jdr_min_frames,
                jdr_drop_without_key,
                stats_only,
            )?;
            export(&session, image.as_deref(), &out, &o, quiet)
        }
        Cmd::Gui { port, no_browser } => gui::run(port, !no_browser),
        Cmd::Info { image } => info(&image),
        Cmd::List { image, out } => list(&image, out.as_deref()),
        Cmd::Extract {
            image,
            path,
            out,
            max_bytes,
        } => extract(&image, &path, &out, max_bytes),
        Cmd::Dump {
            image,
            offset,
            len,
            out,
        } => dump(&image, &offset, &len, &out),
        Cmd::Recover {
            image,
            out,
            reference,
            codec,
            fps,
            scope,
            vendor,
            max_gap_ms,
            stats_only,
            jdr_min_frames,
            jdr_drop_without_key,
            format,
            group,
            from,
            to,
            camera,
            quiet,
            no_audio,
            save_session,
            max_gap_kib,
            min_frames,
            keep_leading,
            no_fs,
            no_containers,
            no_streams,
            no_h26x,
            no_mjpeg,
            no_mpeg4,
            no_mpeg12,
            no_mj2k,
            range_gb,
            copy_live,
            volume,
        } => recover(
            &image,
            &out,
            &reference,
            codec,
            fps,
            scope,
            vendor,
            max_gap_ms,
            stats_only,
            jdr_min_frames,
            jdr_drop_without_key,
            ClipExtra {
                format,
                group,
                from,
                to,
                camera,
                quiet,
                save_session,
                no_audio,
                no_h26x,
                no_mjpeg,
                no_mpeg4,
                no_mpeg12,
                no_mj2k,
                range_gb,
                copy_live,
                volume,
            },
            max_gap_kib,
            min_frames,
            keep_leading,
            no_fs,
            no_containers,
            no_streams,
        ),
    };
    if let (Err(e), Some(out)) = (&res, &err_out) {
        // The progress line ends with '\r': start the message on a new line,
        // and leave it next to the results for later.
        eprintln!();
        let msg = format!("{e:#}");
        if out.is_dir() {
            std::fs::write(out.join("videorec_error.txt"), format!("{msg}\n")).ok();
        }
    }
    res
}
