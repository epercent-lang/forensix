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

/// The 19 character cells of the text line in the first frame of `file`.
fn cells(ffmpeg: &Path, file: &Path, w: usize, h: usize) -> Option<Vec<Glyph>> {
    let sh = h / 4;
    let out = Command::new(ffmpeg)
        .args(["-v", "error", "-i"])
        .arg(file)
        .args(["-frames:v", "1", "-vf"])
        .arg(format!("crop={w}:{sh}:0:{}", h - sh))
        .args(["-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let px = out.stdout;
    if px.len() != w * sh * 3 {
        return None;
    }
    // Text pixels: bright and clearly coloured.
    let mask: Vec<bool> = px
        .chunks_exact(3)
        .map(|c| {
            let (mx, mn) = (c.iter().max().unwrap(), c.iter().min().unwrap());
            *mx >= 140 && mx - mn >= 70
        })
        .collect();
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
    let th = y1 + 1 - y0;
    if !(8..=120).contains(&th) {
        return None;
    }
    let cols: Vec<usize> = (0..w)
        .map(|x| (y0..=y1).filter(|y| mask[y * w + x]).count())
        .collect();
    // The line: columns with text, joined over gaps narrower than its height.
    let mut best = (0usize, 0usize);
    let mut x = 0;
    while x < w {
        if cols[x] == 0 {
            x += 1;
            continue;
        }
        let (start, mut end, mut gap) = (x, x, 0);
        while x < w && gap <= th {
            if cols[x] > 0 {
                end = x;
                gap = 0;
            } else {
                gap += 1;
            }
            x += 1;
        }
        if end - start > best.1 - best.0 {
            best = (start, end + 1);
        }
    }
    let (x0, x1) = best;
    // The outer edges move with the shape of the first and last digit, so
    // the grid is the one whose 20 cell borders cross the least text.
    let mut grid = (f64::MAX, x0 as f64, (x1 - x0) as f64 / 19.0);
    let rough = (x1 - x0) as f64 / 19.0;
    for pi in 0..=40 {
        let p = rough * (0.95 + pi as f64 * 0.005);
        for oi in 0..=24 {
            let o = x0 as f64 - rough * 0.3 + oi as f64 * rough * 0.025;
            let cost: f64 = (0..=19)
                .map(|i| {
                    let x = (o + i as f64 * p).round();
                    if x < 0.0 || x as usize >= w { 0.0 } else { cols[x as usize] as f64 }
                })
                .sum::<f64>()
                // Text left outside the grid counts as crossed.
                + (0..w)
                    .filter(|x| (*x as f64) < o - 1.0 || *x as f64 > o + 19.0 * p + 1.0)
                    .filter(|x| *x >= x0 && *x < x1)
                    .map(|x| cols[x] as f64)
                    .sum::<f64>();
            if cost < grid.0 {
                grid = (cost, o, p);
            }
        }
    }
    let (x0, pitch) = (grid.1.max(0.0), grid.2);
    // 19 cells of about half to once the height.
    if pitch < th as f64 * 0.35 || pitch > th as f64 * 1.1 {
        return None;
    }
    let mut out = vec![];
    let mut mass = vec![];
    for i in 0..19 {
        let (a, b) = (x0 + i as f64 * pitch, x0 + (i + 1) as f64 * pitch);
        let mut g = [false; GW * GH];
        for gy in 0..GH {
            for gx in 0..GW {
                let sx = (a + (gx as f64 + 0.5) * (b - a) / GW as f64) as usize;
                let sy = y0 + ((gy as f64 + 0.5) * th as f64 / GH as f64) as usize;
                g[gy * GW + gx] = mask[sy.min(sh - 1) * w + sx.min(w - 1)];
            }
        }
        mass.push(g.iter().filter(|m| **m).count());
        out.push(g);
    }
    // The cell between date and time is empty, and digits are not.
    let digit_mass = DIGITS.iter().map(|i| mass[*i]).min()?;
    (mass[10] * 8 < GW * GH && digit_mass * 8 > GW * GH).then_some(out)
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

/// Gives a start time to undated carved streams. Returns (files read, learned from).
pub fn date_streams(ffmpeg: &Path, out: &Path, items: &mut [Recovered]) -> (usize, usize) {
    let size = |it: &Recovered| Some((it.width? as usize, it.height? as usize));
    // Learn: per digit, how often each grid point is set. The seconds are
    // left out, the first frame kept may be a moment after the known time.
    let mut sums = vec![[0u32; GW * GH]; 10];
    let mut seen = [0u32; 10];
    let mut learned = 0;
    for it in items.iter().filter(|i| {
        i.start_time.is_some() && matches!(i.kind.as_str(), "carved_indexed" | "fs_live_file")
    }) {
        if learned >= 60 {
            break;
        }
        let (Some((w, h)), Some(want)) =
            (size(it), it.start_time.as_deref().and_then(digits_of))
        else {
            continue;
        };
        let Some(c) = cells(ffmpeg, &out.join(&it.output), w, h) else {
            continue;
        };
        learned += 1;
        for (k, cell) in DIGITS.iter().enumerate().take(12) {
            let d = want[k] as usize;
            seen[d] += 1;
            for (s, m) in sums[d].iter_mut().zip(c[*cell].iter()) {
                *s += *m as u32;
            }
        }
    }
    if learned < 3 || seen.iter().any(|n| *n == 0) {
        return (0, learned);
    }
    // How often each grid point is set, per digit.
    let shapes: Vec<Vec<f32>> = (0..10)
        .map(|d| sums[d].iter().map(|s| *s as f32 / seen[d] as f32).collect())
        .collect();
    let mut read = 0;
    for it in items
        .iter_mut()
        .filter(|i| i.kind == "carved_stream" && i.start_time.is_none() && !i.output.is_empty())
    {
        let Some((w, h)) = size(it) else {
            continue;
        };
        let Some(c) = cells(ffmpeg, &out.join(&it.output), w, h) else {
            continue;
        };
        let mut d = [0u32; 14];
        let mut worst = 0f32;
        for (k, cell) in DIGITS.iter().enumerate() {
            let (dist, digit) = (0..10)
                .map(|x| {
                    let n: f32 = shapes[x]
                        .iter()
                        .zip(c[*cell].iter())
                        .map(|(a, b)| (a - *b as u8 as f32).abs())
                        .sum();
                    (n, x as u32)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .unwrap();
            d[k] = digit;
            worst = worst.max(dist);
        }
        let (y, mo, da) = (
            d[0] * 1000 + d[1] * 100 + d[2] * 10 + d[3],
            d[4] * 10 + d[5],
            d[6] * 10 + d[7],
        );
        let (hh, mi, ss) = (d[8] * 10 + d[9], d[10] * 10 + d[11], d[12] * 10 + d[13]);
        let t = format!("{y:04}-{mo:02}-{da:02}T{hh:02}:{mi:02}:{ss:02}");
        if std::env::var_os("VIDEOREC_OSD_DEBUG").is_some() {
            eprintln!("osd {}: {t} worst {worst}", it.output);
        }
        if worst * 4.0 > (GW * GH) as f32
            || !(2000..2100).contains(&y)
            || crate::jdr::parse_time(&t, false).is_none()
        {
            continue;
        }
        it.start_time = Some(t);
        it.notes = format!(
            "{}; time read from the picture of the first frame (digit shapes learned from {learned} dated recordings)",
            it.notes
        );
        read += 1;
    }
    (read, learned)
}
