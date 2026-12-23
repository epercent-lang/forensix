//! Rebuilds deleted recordings from an index (`moov`) that survived them.
//!
//! The index says where in the file every frame began and how long it was.
//! The file's clusters are no longer linked, and on recorders that write two
//! files at once they alternate with the other file's clusters. A cluster in
//! which a frame begins can be recognised: at the position the index gives,
//! there must be a NAL length that fits that frame. Starting from the last
//! cluster, right before the index, each earlier cluster is looked for among
//! the free clusters before the one found last. Clusters in which no frame
//! begins (the inside of a large keyframe) carry no such mark; they are
//! placed when the free clusters between their marked neighbours leave only
//! one way to do it, and otherwise by position, which the notes report.

use crate::container::Index;
use crate::io::Source;
use crate::mp4::{self, Mp4Writer};
use crate::ranges::Ranges;
use crate::report::{self, Recovered};
use anyhow::Result;
use std::collections::HashSet;
use std::path::Path;

pub struct Vol {
    pub start: u64,
    pub end: u64,
    pub cluster: u64,
    pub allocated: Ranges,
}

/// How far back (in clusters) an earlier cluster is looked for.
const REACH: u64 = 512;

#[derive(Clone, Copy, PartialEq)]
enum Place {
    Unknown,
    /// Recognised by a frame start, or the only way left.
    Sure(u64),
    /// No mark and more than one way: placed by position.
    Guess(u64),
}

struct Job<'a> {
    ix: &'a Index,
    vol: &'a Vol,
    n: usize,
    /// Per file cluster: (offset in cluster, frame size) of frames starting there.
    marks: Vec<Vec<(u32, u32)>>,
    place: Vec<Place>,
}

fn nal_ok(b: &[u8], size: u32) -> Option<bool> {
    let l = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    let good = l >= 1 && l <= size - 4 && b[4] & 0x80 == 0 && matches!(b[4] & 0x1f, 1 | 5..=9);
    good.then_some(l == size - 4)
}

impl Job<'_> {
    fn free(&self, p: u64, claimed: &HashSet<u64>) -> bool {
        p >= self.vol.start
            && p + self.vol.cluster <= self.vol.end
            && self.vol.allocated.containing(p).is_none()
            && !claimed.contains(&p)
    }

    /// Whether the cluster at `p` holds every frame start of file cluster `k`.
    fn fits(&self, src: &Source, k: usize, p: u64) -> bool {
        // A length that fits the frame is already a rare thing to find by
        // chance (a frame with parameter sets in front has several NALs, so
        // the first length need not be the whole frame).
        for &(o, size) in &self.marks[k] {
            let Ok(b) = src.read_vec(p + o as u64, 5) else {
                return false;
            };
            if b.len() != 5 || nal_ok(&b, size).is_none() {
                return false;
            }
        }
        !self.marks[k].is_empty()
    }
}

const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408,
    449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066,
    2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630,
    9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794,
    32767,
];
const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Decodes one block of IMA ADPCM in the WAV layout (a 4-byte header per
/// channel, then 4 bytes per channel in turn) to mono signed 16-bit PCM.
fn ima_block(b: &[u8], channels: usize, samples: usize) -> Vec<u8> {
    let mut pcm = vec![0i32; samples];
    for ch in 0..channels {
        let h = &b[4 * ch..];
        let mut pred = i16::from_le_bytes([h[0], h[1]]) as i32;
        let mut idx = (h[2] as i32).min(88);
        pcm[0] += pred;
        let mut n = 1;
        let mut p = 4 * channels + 4 * ch;
        while p + 4 <= b.len() && n < samples {
            for k in 0..8 {
                if n >= samples {
                    break;
                }
                let nib = (b[p + k / 2] >> (4 * (k % 2))) as i32 & 15;
                let step = STEP[idx as usize];
                let mut d = step >> 3;
                if nib & 4 != 0 {
                    d += step;
                }
                if nib & 2 != 0 {
                    d += step >> 1;
                }
                if nib & 1 != 0 {
                    d += step >> 2;
                }
                pred = (if nib & 8 != 0 { pred - d } else { pred + d }).clamp(-32768, 32767);
                idx = (idx + INDEX[(nib & 7) as usize]).clamp(0, 88);
                pcm[n] += pred;
                n += 1;
            }
            p += 4 * channels;
        }
    }
    pcm.iter()
        .flat_map(|s| ((s / channels as i32) as i16).to_le_bytes())
        .collect()
}

impl Job<'_> {
    /// Bytes of the file at `off`, when every cluster under them was placed;
    /// the flag says whether one of them was placed by position only.
    fn read(&self, src: &Source, off: u64, len: u64) -> Option<(Vec<u8>, bool)> {
        let cs = self.vol.cluster;
        let mut data = Vec::with_capacity(len as usize);
        let (mut pos, mut guess) = (off, false);
        while pos < off + len {
            let take = (cs - pos % cs).min(off + len - pos);
            let p = match self.place.get(file_cluster(pos, cs))? {
                Place::Unknown => return None,
                Place::Sure(p) => *p,
                Place::Guess(p) => {
                    guess = true;
                    *p
                }
            };
            let b = src.read_vec(p + pos % cs, take as usize).ok()?;
            if b.len() as u64 != take {
                return None;
            }
            data.extend_from_slice(&b);
            pos += take;
        }
        Some((data, guess))
    }
}

fn file_cluster(off: u64, cs: u64) -> usize {
    (off / cs) as usize
}

pub fn rebuild(
    src: &Source,
    vols: &[Vol],
    indexes: &[Index],
    out: &Path,
    mut id: usize,
) -> Result<(Vec<Recovered>, usize, Vec<(u64, u64)>)> {
    let mut claimed: HashSet<u64> = HashSet::new();
    let mut jobs = vec![];
    for ix in indexes {
        let Some(vol) = vols
            .iter()
            .find(|v| v.start <= ix.offset && ix.offset < v.end && v.cluster >= 512)
        else {
            continue;
        };
        let cs = vol.cluster;
        let n = ix.sizes.len().min(ix.offsets.len());
        if n < 15 || ix.config.is_none() {
            continue;
        }
        let last = file_cluster(ix.offsets[n - 1] + ix.sizes[n - 1] as u64 - 1, cs);
        let mut marks = vec![vec![]; last + 1];
        for i in 0..n {
            let (o, s) = (ix.offsets[i], ix.sizes[i]);
            if s >= 6 && o % cs + 5 <= cs {
                marks[file_cluster(o, cs)].push(((o % cs) as u32, s));
            }
        }
        // Where the file lay: the last frames are right before the index.
        let from = ix.offset.saturating_sub(8 * cs).max(vol.start);
        let buf = src.read_vec(from, (ix.offset - from) as usize)?;
        let mut votes: Vec<(u64, usize, u64)> = vec![]; // (phase, file cluster, cluster start)
        for i in (n.saturating_sub(16)..n).rev() {
            let (o, s) = (ix.offsets[i], ix.sizes[i]);
            if s < 6 {
                continue;
            }
            let needle = (s - 4).to_be_bytes();
            for hit in memchr::memmem::find_iter(&buf, &needle) {
                if hit + 5 > buf.len() || nal_ok(&buf[hit..hit + 5], s) != Some(true) {
                    continue;
                }
                let p = from + hit as u64;
                let Some(start) = p.checked_sub(o % cs) else {
                    continue;
                };
                votes.push((start % cs, file_cluster(o, cs), start));
            }
        }
        let Some(phase) = votes
            .iter()
            .map(|v| v.0)
            .max_by_key(|ph| votes.iter().filter(|v| v.0 == *ph).count())
            .filter(|ph| votes.iter().filter(|v| v.0 == *ph).count() >= 2)
        else {
            continue;
        };
        let Some(&(_, k0, p0)) = votes
            .iter()
            .filter(|v| v.0 == phase)
            .max_by_key(|v| (v.1, v.2))
        else {
            continue;
        };
        let mut job = Job {
            ix,
            vol,
            n,
            marks,
            place: vec![Place::Unknown; last + 1],
        };
        job.place[k0] = Place::Sure(p0);
        claimed.insert(p0);
        // Backward from the anchor, then forward to the index.
        let mut at = p0;
        for k in (0..k0).rev() {
            if job.marks[k].is_empty() {
                continue;
            }
            let mut p = at;
            for _ in 0..REACH {
                let Some(q) = p.checked_sub(cs).filter(|q| *q >= vol.start) else {
                    break;
                };
                p = q;
                if job.free(p, &claimed) && job.fits(src, k, p) {
                    job.place[k] = Place::Sure(p);
                    claimed.insert(p);
                    at = p;
                    break;
                }
            }
        }
        let mut at = p0;
        for k in k0 + 1..=last {
            if job.marks[k].is_empty() {
                continue;
            }
            let mut p = at + cs;
            while p < ix.offset && p < at + REACH * cs {
                if job.fits(src, k, p) {
                    job.place[k] = Place::Sure(p);
                    claimed.insert(p);
                    at = p;
                    break;
                }
                p += cs;
            }
        }
        // The index follows the last frame: the cluster it starts in is, as
        // far as can be told, the last one of the file.
        let p_last = p0 + (ix.offset - p0) / cs * cs;
        if last > k0 && job.place[last] == Place::Unknown && p_last > at {
            job.place[last] = Place::Guess(p_last);
        }
        jobs.push(job);
    }

    // Clusters without a mark, between two that were found.
    for sure_only in [true, false] {
        loop {
            let mut changed = false;
            for j in 0..jobs.len() {
                let cs = jobs[j].vol.cluster;
                let mut k = 0;
                while k < jobs[j].place.len() {
                    if jobs[j].place[k] != Place::Unknown {
                        k += 1;
                        continue;
                    }
                    let k1 = k;
                    while k < jobs[j].place.len() && jobs[j].place[k] == Place::Unknown {
                        k += 1;
                    }
                    let run = k1..k;
                    let (Some(a), Some(b)) = (
                        k1.checked_sub(1).map(|x| jobs[j].place[x]),
                        jobs[j].place.get(k).copied(),
                    ) else {
                        continue;
                    };
                    let (Place::Sure(a) | Place::Guess(a), Place::Sure(b) | Place::Guess(b)) =
                        (a, b)
                    else {
                        continue;
                    };
                    if b <= a || (b - a) / cs > 4 * REACH {
                        continue;
                    }
                    let cand: Vec<u64> = (1..(b - a) / cs)
                        .map(|i| a + i * cs)
                        .filter(|p| jobs[j].free(*p, &claimed))
                        .collect();
                    let unmarked = run.clone().all(|x| jobs[j].marks[x].is_empty());
                    let m = run.len();
                    if cand.len() == m && (unmarked || !sure_only) {
                        for (x, p) in run.zip(cand) {
                            jobs[j].place[x] = if unmarked { Place::Sure(p) } else { Place::Guess(p) };
                            claimed.insert(p);
                        }
                        changed = true;
                    } else if !sure_only && cand.len() > m && unmarked {
                        // Spread over the candidates in order.
                        for (i, x) in run.enumerate() {
                            let p = cand[i * cand.len() / m];
                            jobs[j].place[x] = Place::Guess(p);
                            claimed.insert(p);
                        }
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    let mut items = vec![];
    let mut used: Vec<(u64, u64)> = vec![];
    let tried = jobs.len();
    for job in &jobs {
        let (ix, cs) = (job.ix, job.vol.cluster);
        let cfg = ix.config.as_ref().unwrap();
        let Some(entry) = mp4::sample_entry(cfg) else {
            continue;
        };
        // A damaged time table can give an absurd rate.
        let fps = cfg.fps.filter(|f| (1.0..=240.0).contains(f)).unwrap_or(30.0);
        // Frames whose every byte lies in a placed cluster.
        let mut frames: Vec<(usize, Vec<u8>, bool)> = vec![];
        let (mut waiting, mut guessed) = (true, 0usize);
        for i in 0..job.n {
            let (o, s) = (ix.offsets[i], ix.sizes[i] as u64);
            let key = ix.keys.is_empty() || ix.keys.binary_search(&(i as u32 + 1)).is_ok();
            let got = if s >= 6 { job.read(src, o, s) } else { None };
            let mut whole = got.is_some();
            let (data, guess) = got.unwrap_or_default();
            // The NAL lengths inside must add up to the frame.
            let mut q = 0usize;
            while whole && q < data.len() {
                if q + 4 > data.len() {
                    whole = false;
                    break;
                }
                q += 4 + u32::from_be_bytes([data[q], data[q + 1], data[q + 2], data[q + 3]]) as usize;
            }
            whole &= q == data.len();
            if !whole {
                waiting = true;
                continue;
            }
            if waiting && !key {
                continue;
            }
            waiting = false;
            guessed += guess as usize;
            frames.push((i, data, key));
        }
        if frames.len() < 15 {
            continue;
        }
        let stem = format!("rec_{id:05}_{:012x}", ix.offset);
        let path = out.join(format!("{stem}.mp4"));
        let mut w = Mp4Writer::create(&path)?;
        let delta = (90000.0 / fps).round().max(1.0) as u32;
        let mut durations = vec![];
        for (x, (i, data, key)) in frames.iter().enumerate() {
            w.add_sample(data, *key)?;
            let next = frames.get(x + 1).map_or(i + 1, |f| f.0);
            durations.push((next - i) as u32 * delta);
        }
        // Sound for the span of the frames kept; a block that is not there
        // becomes silence, so the rest stays in step with the picture.
        let mut sound = None;
        if let Some(a) = &ix.audio {
            let per = a.samples as f64 / a.rate as f64;
            let b0 = (frames[0].0 as f64 / fps / per) as usize;
            let b1 = (((frames[frames.len() - 1].0 + 1) as f64 / fps / per).ceil() as usize)
                .min(a.blocks.len());
            let (mut have, mut all) = (0usize, 0usize);
            for &off in a.blocks.get(b0..b1).unwrap_or(&[]) {
                all += 1;
                let pcm = match job.read(src, off, a.block as u64) {
                    Some((b, _)) => {
                        have += 1;
                        ima_block(&b, a.channels as usize, a.samples as usize)
                    }
                    None => vec![0u8; a.samples as usize * 2],
                };
                w.add_audio(&pcm, a.rate)?;
            }
            sound = Some((have, all));
        }
        w.finish_timed(&entry, 90000, &durations)?;
        let first = frames[0].0;
        let places: Vec<u64> = job
            .place
            .iter()
            .filter_map(|p| match p {
                Place::Sure(p) | Place::Guess(p) => Some(*p),
                Place::Unknown => None,
            })
            .collect();
        let info = cfg.sps_info();
        let mut notes = vec![format!(
            "rebuilt from the index of a deleted recording at {:#x} ({}): {} of {} frames, {} of {} clusters found",
            ix.offset,
            ix.time_from,
            frames.len(),
            job.n,
            places.len(),
            job.place.len()
        )];
        if guessed > 0 {
            notes.push(format!(
                "{guessed} frames run through clusters placed by position only and may show errors"
            ));
        }
        match sound {
            Some((have, all)) if have > 0 => notes.push(format!(
                "sound: {have} of {all} blocks found, the others are silent"
            )),
            _ => notes.push("video only (audio not rebuilt)".into()),
        }
        used.extend(places.iter().map(|p| (*p, p + cs)));
        items.push(Recovered {
            id,
            kind: "carved_indexed".into(),
            output: path.file_name().unwrap().to_string_lossy().into(),
            size: std::fs::metadata(&path)?.len(),
            sha256: report::sha256_file(&path)?,
            source_start: places.iter().copied().min().unwrap_or(ix.offset),
            source_end: ix.offset,
            codec: Some("h264".into()),
            width: info.as_ref().map(|i| i.width),
            height: info.as_ref().map(|i| i.height),
            frames: Some(frames.len()),
            keyframes: Some(frames.iter().filter(|f| f.2).count()),
            duration_s: Some(durations.iter().map(|d| *d as f64).sum::<f64>() / 90000.0),
            pieces: Some(places.len()),
            config_source: Some(cfg.origin.clone()),
            start_time: ix
                .time
                .as_ref()
                .and_then(|t| crate::jdr::parse_time(t, false))
                .map(|t| crate::jdr::format_time(t + (first as f64 * 1000.0 / fps) as i64)[..19].to_string()),
            status: if frames.len() == job.n && guessed == 0 { "ok" } else { "partial" }.into(),
            notes: notes.join("; "),
            ..Default::default()
        });
        id += 1;
    }
    used.sort_unstable();
    Ok((items, tried, used))
}
