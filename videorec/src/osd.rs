//! Reads the date and time a recorder draws into the picture.
//!
//! Needs an `ffmpeg` program to turn the first frame of a file into pixels;
//! without one nothing is done. The text is expected as one line of coloured
//! fixed-pitch characters in the lower quarter of the frame, in the layout
//! `YYYY?MM?DD hh?mm?ss` (19 cells). No font is built in: the digit shapes
//! are learned from recordings of the same run whose time is already known
//! (from an index or a file name), and the other files are read with them.

use crate::report::Recovered;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GW: usize = 12;
const GH: usize = 16;
type Glyph = [bool; GW * GH];
/// Cells of the 19 that hold digits.
const DIGITS: [usize; 14] = [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18];

pub fn find_ffmpeg() -> Option<PathBuf> {
    let exe = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let mut cand: Vec<PathBuf> = vec![];
    if let Some(p) = std::env::var_os("VIDEOREC_FFMPEG") {
        cand.push(p.into());
    }
    if let Ok(me) = std::env::current_exe()
        && let Some(dir) = me.parent()
    {
        cand.push(dir.join(exe));
    }
    cand.push(exe.into());
    if cfg!(windows) {
        cand.push(r"C:\ffmpeg\bin\ffmpeg.exe".into());
    }
    cand.into_iter().find(|c| {
        Command::new(c)
            .arg("-version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Text pixels (bright and clearly coloured) of the lower quarter of the
/// frame `at` seconds into `file`.
fn frame(ffmpeg: &Path, file: &Path, w: usize, h: usize, at: u32) -> Option<Vec<bool>> {
    let sh = h / 4;
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-ss", &at.to_string(), "-i"])
        .arg(file)
        .args(["-frames:v", "1", "-vf"])
        .arg(format!("crop={w}:{sh}:0:{}", h - sh))
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let px = out.stdout;
    (px.len() == w * sh * 3).then(|| {
        px.chunks_exact(3)
            .map(|c| {
                let (mx, mn) = (c.iter().max().unwrap(), c.iter().min().unwrap());
                *mx >= 140 && mx - mn >= 70
            })
            .collect()
    })
}

/// Rows of the text line: around the row with the most text pixels.
fn band(mask: &[bool], w: usize) -> Option<(usize, usize)> {
    let sh = mask.len() / w;
    let rows: Vec<usize> = (0..sh)
        .map(|y| mask[y * w..(y + 1) * w].iter().filter(|m| **m).count())
        .collect();
    let peak = (0..sh).max_by_key(|y| rows[*y])?;
    if rows[peak] < 40 {
        return None;
    }
    let (mut y0, mut y1) = (peak, peak);
    while y0 > 0 && rows[y0 - 1] > 3 {
        y0 -= 1;
    }
    while y1 + 1 < sh && rows[y1 + 1] > 3 {
        y1 += 1;
    }
    (8..=120).contains(&(y1 + 1 - y0)).then_some((y0, y1))
}

/// Where a text line was found: rows and columns.
type Place = (usize, usize, usize, usize);

/// Ways to cut the text in rows `y0..=y1` (columns `xa..xb`) into the 14
/// digits of `YYYY?MM?DD hh?mm?ss`, the plainest first. A separator is
/// either stuck to the digit before it (a run wider than a digit) or a run
/// of its own, which is skipped; a run as wide as several digits is cut
/// evenly. `strict` allows only a line that is used up exactly.
fn split(
    mask: &[bool],
    w: usize,
    (y0, y1, xa, xb): Place,
    strict: bool,
) -> Vec<(Vec<Glyph>, Place)> {
    let sh = mask.len() / w;
    let th = y1 + 1 - y0;
    let cols: Vec<usize> = (0..w)
        .map(|x| {
            if x < xa || x >= xb {
                0
            } else {
                (y0..=y1).filter(|y| mask[y * w + x]).count()
            }
        })
        .collect();
    let mut runs: Vec<(usize, usize)> = vec![];
    let mut x = 0;
    while x < w {
        if cols[x] == 0 {
            x += 1;
            continue;
        }
        let start = x;
        while x < w && cols[x] > 0 {
            x += 1;
        }
        // A separator is four columns wide here; less is noise.
        if x - start > 2 {
            runs.push((start, x));
        }
    }
    let mut groups: Vec<Vec<(usize, usize)>> = vec![];
    for r in runs {
        match groups.last_mut() {
            Some(g) if r.0 - g.last().unwrap().1 <= th => g.push(r),
            _ => groups.push(vec![r]),
        }
    }
    let Some(line) = groups
        .into_iter()
        .max_by_key(|g| g.last().unwrap().1 - g[0].0)
    else {
        return vec![];
    };
    let mut widths: Vec<usize> = line.iter().map(|r| r.1 - r.0).collect();
    widths.sort_unstable();
    let wd = widths[widths.len() / 2];
    if line.len() < 8 || wd < 4 || wd > th * 2 {
        return vec![];
    }
    let wide = |n: usize| n * 20 > wd * 27;
    let Some(cell) = widths.iter().copied().filter(|x| !wide(*x)).max() else {
        return vec![];
    };
    let glyph = |a: usize, b: usize| {
        let mut g = [false; GW * GH];
        for gy in 0..GH {
            for gx in 0..GW {
                let sx = a + ((gx as f64 + 0.5) * cell as f64 / GW as f64) as usize;
                let sy = y0 + ((gy as f64 + 0.5) * th as f64 / GH as f64) as usize;
                g[gy * GW + gx] = sx < b.min(a + cell) && mask[sy.min(sh - 1) * w + sx.min(w - 1)];
            }
        }
        g
    };
    let mut ways = vec![];
    // A run wider than a digit is a digit with its separator, or several
    // digits that touch; where the width does not tell, both are tried.
    for (skip, multi) in (0..if strict { 1 } else { 3.min(line.len()) })
        .flat_map(|s| [(s, false), (s, true)])
        .filter(|x| !(strict && x.1))
    {
        let mut out = vec![];
        let mut it = line[skip..].iter();
        let mut ok = true;
        'runs: while let Some(r) = it.next() {
            let n = r.1 - r.0;
            // Digits in this run, and whether a separator hangs on the last.
            let (count, with_sep) = if !wide(n) {
                (1, false)
            } else if n * 10 <= wd * 19 || !multi {
                (1, true)
            } else {
                (((n as f64 / (wd as f64 * 1.08)).round() as usize).max(2), false)
            };
            for k in 0..count {
                let a = r.0 + k * n / count;
                out.push(glyph(a, if count == 1 { r.1 } else { r.0 + (k + 1) * n / count }));
                if out.len() == 14 {
                    break 'runs;
                }
                if matches!(out.len(), 4 | 6 | 10 | 12) && k + 1 == count && !with_sep {
                    if it.next().is_none() {
                        ok = false;
                        break 'runs;
                    }
                }
            }
        }
        let left = it.count();
        if ok && out.len() == 14 && (left == 0 || !strict && left <= 3) {
            ways.push((out, (y0, y1, line[0].0, line[line.len() - 1].1)));
        }
    }
    ways
}

fn digits_of(t: &str) -> Option<Vec<u8>> {
    // YYYY-MM-DDThh:mm:ss
    let b = t.as_bytes();
    (b.len() >= 19).then(|| {
        DIGITS
            .iter()
            .map(|i| b[*i].wrapping_sub(b'0'))
            .collect::<Vec<u8>>()
    })
    .filter(|d| d.iter().all(|x| *x < 10))
}

fn median(mut v: Vec<usize>) -> usize {
    v.sort_unstable();
    v[v.len() / 2]
}

/// Gives a start time to undated carved streams. Returns (files read, learned from).
pub fn date_streams(ffmpeg: &Path, out: &Path, items: &mut [Recovered]) -> (usize, usize) {
    let debug = std::env::var_os("VIDEOREC_OSD_DEBUG").is_some();
    let size = |it: &Recovered| Some((it.width? as usize, it.height? as usize));
    // Learn: per digit, how often each grid point is set. The seconds are
    // left out, the first frame kept may be a moment after the known time.
    let mut sums = vec![[0u32; GW * GH]; 10];
    let mut seen = [0u32; 10];
    let mut places: Vec<(usize, usize, Place)> = vec![];
    for it in items.iter().filter(|i| {
        i.start_time.is_some() && matches!(i.kind.as_str(), "carved_indexed" | "fs_live_file")
    }) {
        if places.len() >= 60 {
            break;
        }
        let (Some((w, h)), Some(want)) =
            (size(it), it.start_time.as_deref().and_then(digits_of))
        else {
            continue;
        };
        let Some(mask) = frame(ffmpeg, &out.join(&it.output), w, h, 0) else {
            continue;
        };
        let Some((y0, y1)) = band(&mask, w) else {
            continue;
        };
        let Some((c, place)) = split(&mask, w, (y0, y1, 0, w), true).into_iter().next() else {
            continue;
        };
        places.push((w, h, place));
        for (k, glyph) in c.iter().enumerate().take(12) {
            let d = want[k] as usize;
            seen[d] += 1;
            for (s, m) in sums[d].iter_mut().zip(glyph.iter()) {
                *s += *m as u32;
            }
        }
    }
    let learned = places.len();
    if learned < 3 || seen.iter().any(|n| *n == 0) {
        return (0, learned);
    }
    // How often each grid point is set, per digit.
    let shapes: Vec<Vec<f32>> = (0..10)
        .map(|d| sums[d].iter().map(|s| *s as f32 / seen[d] as f32).collect())
        .collect();
    // The text reads as a time when every digit is close to a learned shape.
    let read = |c: &[Glyph]| -> Option<(f32, i64)> {
        let mut d = [0i64; 14];
        let mut worst = 0f32;
        for (k, glyph) in c.iter().enumerate() {
            let (dist, digit) = (0..10)
                .map(|x| {
                    let n: f32 = shapes[x]
                        .iter()
                        .zip(glyph.iter())
                        .map(|(a, b)| (a - *b as u8 as f32).abs())
                        .sum();
                    (n, x as i64)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            d[k] = digit;
            worst = worst.max(dist);
        }
        let y = d[0] * 1000 + d[1] * 100 + d[2] * 10 + d[3];
        let t = format!(
            "{y:04}-{}{}-{}{}T{}{}:{}{}:{}{}",
            d[4], d[5], d[6], d[7], d[8], d[9], d[10], d[11], d[12], d[13]
        );
        if worst * 4.0 > (GW * GH) as f32 || !(2000..2100).contains(&y) {
            return None;
        }
        Some((worst, crate::jdr::parse_time(&t, false)?))
    };
    let mut done = 0;
    for it in items
        .iter_mut()
        .filter(|i| i.kind == "carved_stream" && i.start_time.is_none() && !i.output.is_empty())
    {
        let Some((w, h)) = size(it) else {
            continue;
        };
        // Where the line was in the recordings learned from, for frames in
        // which something else outshines it.
        let known: Vec<&Place> = places
            .iter()
            .filter(|p| p.0 == w && p.1 == h)
            .map(|p| &p.2)
            .collect();
        let hint = (!known.is_empty()).then(|| {
            let (y0, y1) = (
                median(known.iter().map(|p| p.0).collect()),
                median(known.iter().map(|p| p.1).collect()),
            );
            let th = y1 + 1 - y0;
            (
                y0,
                y1,
                median(known.iter().map(|p| p.2).collect()).saturating_sub(2 * th),
                (median(known.iter().map(|p| p.3).collect()) + 2 * th).min(w),
            )
        });
        let length = it.duration_s.unwrap_or(0.0);
        // (seconds into the file, time read there in ms)
        let mut reads: Vec<(u32, i64)> = vec![];
        for at in [0u32, 1, 2, 4, 8, 16] {
            if at > 0 && at as f64 + 0.5 > length {
                break;
            }
            let Some(mask) = frame(ffmpeg, &out.join(&it.output), w, h, at) else {
                continue;
            };
            let mut tries: Vec<Place> = vec![];
            if let Some((y0, y1)) = band(&mask, w) {
                tries.push((y0, y1, 0, w));
            }
            tries.extend(hint);
            let best = tries
                .into_iter()
                .flat_map(|p| split(&mask, w, p, false))
                .filter_map(|(c, _)| read(&c))
                .min_by(|a, b| a.0.total_cmp(&b.0));
            if debug {
                eprintln!("osd {} +{at}s: {best:?}", it.output);
            }
            if let Some((_, t)) = best {
                reads.push((at, t));
            }
        }
        // Two frames that agree on the clock decide; a single reading
        // stands only when no other frame could be read.
        let start = match reads.len() {
            0 => None,
            1 => Some(reads[0].1 - reads[0].0 as i64 * 1000),
            _ => reads.iter().enumerate().find_map(|(i, a)| {
                reads[i + 1..]
                    .iter()
                    .any(|b| ((b.1 - a.1) - (b.0 as i64 - a.0 as i64) * 1000).abs() <= 1000)
                    .then_some(a.1 - a.0 as i64 * 1000)
            }),
        };
        let Some(start) = start else {
            continue;
        };
        it.start_time = Some(crate::jdr::format_time(start)[..19].to_string());
        it.notes = format!(
            "{}; time read from the picture ({} frames read, digit shapes learned from {learned} dated recordings)",
            it.notes,
            reads.len()
        );
        done += 1;
    }
    (done, learned)
}

#[cfg(test)]
mod tests {
    use crate::report::Recovered;

    /// OSD_DIR holds one-frame MP4 files (1920x1080); those named
    /// `YYYYMMDD_hhmmss_*` are the dated ones to learn from.
    #[test]
    #[ignore]
    fn probe() {
        let ff = super::find_ffmpeg().unwrap();
        let dir = std::path::PathBuf::from(std::env::var("OSD_DIR").unwrap());
        let mut items = vec![];
        for e in std::fs::read_dir(&dir).unwrap() {
            let name = e.unwrap().file_name().to_string_lossy().to_string();
            let b = name.as_bytes();
            let dated = b.len() > 15 && b[8] == b'_' && b[..8].iter().all(u8::is_ascii_digit);
            items.push(Recovered {
                kind: if dated { "carved_indexed" } else { "carved_stream" }.into(),
                start_time: dated.then(|| {
                    format!(
                        "{}-{}-{}T{}:{}:{}",
                        &name[..4], &name[4..6], &name[6..8], &name[9..11], &name[11..13], &name[13..15]
                    )
                }),
                output: name,
                width: Some(1920),
                height: Some(1080),
                ..Default::default()
            });
        }
        let n = super::date_streams(&ff, &dir, &mut items);
        eprintln!("{n:?}");
        for it in items.iter().filter(|i| i.kind == "carved_stream") {
            eprintln!("{} -> {:?}", it.output, it.start_time);
        }
    }
}
