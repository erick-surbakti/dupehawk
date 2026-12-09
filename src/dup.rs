use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Instant, UNIX_EPOCH};

/// Live counters the UI polls while the search runs.
/// phase 0 = not started, 1 = prefix hashing (units: files), 2 = full hashing (units: bytes), 3 = done.
pub static PHASE: AtomicU64 = AtomicU64::new(0);
pub static DONE: AtomicU64 = AtomicU64::new(0);
pub static TOTAL: AtomicU64 = AtomicU64::new(0);

#[derive(Serialize)]
pub struct Progress {
    pub phase: u64,
    pub done: u64,
    pub total: u64,
}

pub fn progress() -> Progress {
    Progress {
        phase: PHASE.load(Relaxed),
        done: DONE.load(Relaxed),
        total: TOTAL.load(Relaxed),
    }
}

fn start_phase(phase: u64, total: u64) {
    DONE.store(0, Relaxed);
    TOTAL.store(total, Relaxed);
    PHASE.store(phase, Relaxed);
}

/// Files up to this size are fully covered by the first-pass hash.
const PARTIAL: u64 = 64 * 1024;
/// The UI only needs the biggest wins; totals still cover every group.
const MAX_GROUPS_RETURNED: usize = 2000;

#[derive(Serialize, Clone)]
pub struct DupFile {
    pub path: String,
    pub modified: u64,
}

#[derive(Serialize, Clone)]
pub struct Group {
    pub id: usize,
    pub size: u64,
    pub files: Vec<DupFile>,
}

pub struct Report {
    pub groups: Vec<Group>,
    pub total_groups: usize,
    pub duplicate_files: u64,
    pub reclaimable: u64,
    pub elapsed_ms: u128,
}

#[derive(Serialize)]
pub struct ReportView<'a> {
    pub groups: &'a [Group],
    pub total_groups: usize,
    pub shown_groups: usize,
    pub duplicate_files: u64,
    pub reclaimable: u64,
    pub elapsed_ms: u128,
}

impl Report {
    pub fn view(&self) -> ReportView<'_> {
        let shown = self.groups.len().min(MAX_GROUPS_RETURNED);
        ReportView {
            groups: &self.groups[..shown],
            total_groups: self.total_groups,
            shown_groups: shown,
            duplicate_files: self.duplicate_files,
            reclaimable: self.reclaimable,
            elapsed_ms: self.elapsed_ms,
        }
    }
}

fn hash_prefix(path: &Path, limit: u64) -> Option<[u8; 32]> {
    let f = File::open(path).ok()?;
    let mut h = blake3::Hasher::new();
    h.update_reader(f.take(limit)).ok()?;
    Some(*h.finalize().as_bytes())
}

fn hash_full(path: &Path) -> Option<[u8; 32]> {
    let f = File::open(path).ok()?;
    let mut h = blake3::Hasher::new();
    h.update_reader(f).ok()?;
    Some(*h.finalize().as_bytes())
}

fn regroup(
    items: Vec<(u64, [u8; 32], PathBuf)>,
) -> Vec<(u64, Vec<PathBuf>)> {
    let mut map: HashMap<(u64, [u8; 32]), Vec<PathBuf>> = HashMap::new();
    for (size, hash, path) in items {
        map.entry((size, hash)).or_default().push(path);
    }
    map.into_iter()
        .filter(|(_, v)| v.len() > 1)
        .map(|((size, _), v)| (size, v))
        .collect()
}

pub fn find(candidates: &HashMap<u64, Vec<PathBuf>>) -> Report {
    // Hashing is dominated by opening files, not by CPU, so use many more
    // threads than cores to keep the disk and the OS file cache busy.
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(cores * 8)
        .build()
        .expect("thread pool");
    let report = pool.install(|| find_inner(candidates));
    PHASE.store(3, Relaxed);
    report
}

fn find_inner(candidates: &HashMap<u64, Vec<PathBuf>>) -> Report {
    let start = Instant::now();

    let flat: Vec<(u64, &PathBuf)> = candidates
        .iter()
        .flat_map(|(s, v)| v.iter().map(move |p| (*s, p)))
        .collect();

    // Pass 1: hash the first 64 KiB of every candidate, in parallel.
    eprintln!("duplicates: pass 1, prefix hash of {} candidates", flat.len());
    start_phase(1, flat.len() as u64);
    let pass1: Vec<(u64, [u8; 32], PathBuf)> = flat
        .par_iter()
        .filter_map(|(s, p)| {
            let r = hash_prefix(p, PARTIAL).map(|h| (*s, h, (*p).clone()));
            DONE.fetch_add(1, Relaxed);
            r
        })
        .collect();
    let stage1 = regroup(pass1);
    eprintln!(
        "duplicates: pass 1 done in {:.1}s, {} groups survive",
        start.elapsed().as_secs_f64(),
        stage1.len()
    );

    // Pass 2: only files bigger than the prefix need a full hash.
    let mut finals: Vec<(u64, Vec<PathBuf>)> = Vec::new();
    let mut big: Vec<(u64, PathBuf)> = Vec::new();
    for (size, paths) in stage1 {
        if size <= PARTIAL {
            finals.push((size, paths));
        } else {
            big.extend(paths.into_iter().map(|p| (size, p)));
        }
    }
    eprintln!(
        "duplicates: pass 2, full hash of {} files ({} bytes)",
        big.len(),
        big.iter().map(|(s, _)| *s).sum::<u64>()
    );
    start_phase(2, big.iter().map(|(s, _)| *s).sum());
    let pass2: Vec<(u64, [u8; 32], PathBuf)> = big
        .par_iter()
        .filter_map(|(s, p)| {
            let r = hash_full(p).map(|h| (*s, h, p.clone()));
            DONE.fetch_add(*s, Relaxed);
            r
        })
        .collect();
    finals.extend(regroup(pass2));

    let mut groups: Vec<Group> = finals
        .into_iter()
        .map(|(size, mut paths)| {
            paths.sort();
            let files = paths
                .iter()
                .map(|p| DupFile {
                    path: p.display().to_string(),
                    modified: std::fs::metadata(p)
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                })
                .collect();
            Group { id: 0, size, files }
        })
        .collect();

    groups.sort_by(|a, b| {
        let wa = a.size * (a.files.len() as u64 - 1);
        let wb = b.size * (b.files.len() as u64 - 1);
        wb.cmp(&wa).then_with(|| a.files[0].path.cmp(&b.files[0].path))
    });
    for (i, g) in groups.iter_mut().enumerate() {
        g.id = i;
    }

    let duplicate_files = groups.iter().map(|g| g.files.len() as u64 - 1).sum();
    let reclaimable = groups
        .iter()
        .map(|g| g.size * (g.files.len() as u64 - 1))
        .sum();

    Report {
        total_groups: groups.len(),
        groups,
        duplicate_files,
        reclaimable,
        elapsed_ms: start.elapsed().as_millis(),
    }
}

fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    let (ma, mb) = (std::fs::metadata(a)?, std::fs::metadata(b)?);
    if ma.len() != mb.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (File::open(a)?, File::open(b)?);
    let (mut ba, mut bb) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let na = read_full(&mut fa, &mut ba)?;
        let nb = read_full(&mut fb, &mut bb)?;
        if na != nb || ba[..na] != bb[..nb] {
            return Ok(false);
        }
        if na == 0 {
            return Ok(true);
        }
    }
}

fn read_full(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

#[derive(Deserialize)]
pub struct Item {
    pub group: usize,
    pub keep: String,
    pub remove: Vec<String>,
}

#[derive(Serialize)]
pub struct Outcome {
    pub path: String,
    pub ok: bool,
    pub message: String,
}

#[derive(Serialize, Default)]
pub struct DeleteResult {
    pub dry_run: bool,
    pub removed: u64,
    pub freed: u64,
    pub outcomes: Vec<Outcome>,
}

/// Every check here exists so that a bug in the UI or a hostile request
/// cannot destroy data: paths must belong to a reported group, one copy is
/// always kept, and the copy is re-verified byte for byte right before it is
/// moved to the Recycle Bin.
pub fn delete(report: &Report, items: Vec<Item>, dry_run: bool) -> Result<DeleteResult, String> {
    let mut seen_groups = HashSet::new();
    for it in &items {
        if !seen_groups.insert(it.group) {
            return Err(format!("group {} appears more than once", it.group));
        }
    }

    let mut res = DeleteResult {
        dry_run,
        ..Default::default()
    };

    for it in items {
        let g = report
            .groups
            .get(it.group)
            .ok_or_else(|| format!("unknown group {}", it.group))?;
        let members: HashSet<&str> = g.files.iter().map(|f| f.path.as_str()).collect();
        if !members.contains(it.keep.as_str()) {
            return Err(format!("keep path is not in group {}", it.group));
        }
        for r in &it.remove {
            if !members.contains(r.as_str()) {
                return Err(format!("path is not in group {}: {r}", it.group));
            }
            if *r == it.keep {
                return Err(format!("cannot remove the file marked to keep: {r}"));
            }
        }
        let uniq: HashSet<&String> = it.remove.iter().collect();
        if uniq.len() != it.remove.len() {
            return Err(format!("duplicate paths in group {}", it.group));
        }

        let keep = Path::new(&it.keep);
        for r in &it.remove {
            let p = Path::new(r);
            let mut push = |ok: bool, message: &str| {
                res.outcomes.push(Outcome {
                    path: r.clone(),
                    ok,
                    message: message.to_string(),
                });
            };
            match same_bytes(keep, p) {
                Ok(true) => {}
                Ok(false) => {
                    push(false, "skipped: file changed since the scan");
                    continue;
                }
                Err(e) => {
                    push(false, &format!("skipped: {e}"));
                    continue;
                }
            }
            if dry_run {
                push(true, "would move to Recycle Bin");
                res.removed += 1;
                res.freed += g.size;
                continue;
            }
            match trash::delete(p) {
                Ok(()) => {
                    push(true, "moved to Recycle Bin");
                    res.removed += 1;
                    res.freed += g.size;
                }
                Err(e) => push(false, &format!("failed: {e}")),
            }
        }
    }
    Ok(res)
}
