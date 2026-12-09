use jwalk::WalkDir;
use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TOP_FILES: usize = 100;

/// True for OneDrive-style placeholders whose data is not stored on this PC.
/// Reading such a file makes Windows download it, so it must never be opened,
/// and it takes no space on disk, so it must not count as used space.
#[cfg(windows)]
fn is_cloud_only(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x4_0000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;
    md.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
fn is_cloud_only(_md: &std::fs::Metadata) -> bool {
    false
}

#[derive(Default)]
struct DirInfo {
    direct_size: u64,
    direct_files: u64,
    total_size: u64,
    total_files: u64,
    children: Vec<PathBuf>,
}

#[derive(Serialize, Clone)]
pub struct BigFile {
    pub path: String,
    pub size: u64,
}

pub struct Scan {
    pub root: PathBuf,
    dirs: HashMap<PathBuf, DirInfo>,
    pub biggest: Vec<BigFile>,
    pub elapsed: Duration,
    pub errors: u64,
    pub cloud_files: u64,
    pub cloud_bytes: u64,
    /// Files that share their size with at least one other file.
    pub candidates: HashMap<u64, Vec<PathBuf>>,
}

#[derive(Serialize)]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub size: u64,
    pub files: u64,
    pub is_dir: bool,
}

#[derive(Serialize)]
pub struct DirView {
    pub path: String,
    pub size: u64,
    pub files: u64,
    pub entries: Vec<Entry>,
}

#[derive(Serialize)]
pub struct Summary {
    pub root: String,
    pub size: u64,
    pub files: u64,
    pub dirs: u64,
    pub errors: u64,
    pub cloud_files: u64,
    pub cloud_bytes: u64,
    pub elapsed_ms: u128,
    pub biggest: Vec<BigFile>,
}

pub fn scan(root: &Path, min_size: u64) -> Scan {
    let start = Instant::now();
    let mut candidates: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    let mut dirs: HashMap<PathBuf, DirInfo> = HashMap::new();
    let mut heap: BinaryHeap<Reverse<(u64, PathBuf)>> = BinaryHeap::new();
    let mut errors = 0u64;
    let mut cloud_files = 0u64;
    let mut cloud_bytes = 0u64;

    dirs.entry(root.to_path_buf()).or_default();

    for entry in WalkDir::new(root).skip_hidden(false).follow_links(false) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                errors += 1;
                continue;
            }
        };
        let path = entry.path();
        let ft = entry.file_type();

        if ft.is_dir() {
            if path != root {
                dirs.entry(path.clone()).or_default();
                if let Some(parent) = path.parent() {
                    dirs.entry(parent.to_path_buf())
                        .or_default()
                        .children
                        .push(path);
                }
            }
        } else if ft.is_file() {
            let size = match entry.metadata() {
                Ok(m) if is_cloud_only(&m) => {
                    cloud_files += 1;
                    cloud_bytes += m.len();
                    continue;
                }
                Ok(m) => m.len(),
                Err(_) => {
                    errors += 1;
                    continue;
                }
            };
            if size >= min_size {
                candidates.entry(size).or_default().push(path.clone());
            }
            if let Some(parent) = path.parent() {
                let d = dirs.entry(parent.to_path_buf()).or_default();
                d.direct_size += size;
                d.direct_files += 1;
            }
            if heap.len() < TOP_FILES {
                heap.push(Reverse((size, path)));
            } else if let Some(Reverse((min, _))) = heap.peek() {
                if size > *min {
                    heap.pop();
                    heap.push(Reverse((size, path)));
                }
            }
        }
    }

    roll_up(&mut dirs, root);
    candidates.retain(|_, v| v.len() > 1);

    let mut biggest: Vec<BigFile> = heap
        .into_iter()
        .map(|Reverse((size, p))| BigFile {
            path: p.display().to_string(),
            size,
        })
        .collect();
    biggest.sort_by(|a, b| b.size.cmp(&a.size));

    Scan {
        root: root.to_path_buf(),
        dirs,
        biggest,
        elapsed: start.elapsed(),
        errors,
        cloud_files,
        cloud_bytes,
        candidates,
    }
}

fn roll_up(dirs: &mut HashMap<PathBuf, DirInfo>, root: &Path) {
    // Iterative post-order so very deep trees cannot overflow the stack.
    let mut order = Vec::with_capacity(dirs.len());
    let mut stack = vec![root.to_path_buf()];
    while let Some(p) = stack.pop() {
        if let Some(d) = dirs.get(&p) {
            stack.extend(d.children.iter().cloned());
        }
        order.push(p);
    }
    for p in order.into_iter().rev() {
        let (mut size, mut files, children) = match dirs.get(&p) {
            Some(d) => (d.direct_size, d.direct_files, d.children.clone()),
            None => continue,
        };
        for c in &children {
            if let Some(cd) = dirs.get(c) {
                size += cd.total_size;
                files += cd.total_files;
            }
        }
        if let Some(d) = dirs.get_mut(&p) {
            d.total_size = size;
            d.total_files = files;
        }
    }
}

impl Scan {
    pub fn summary(&self) -> Summary {
        let root = &self.dirs[&self.root];
        Summary {
            root: self.root.display().to_string(),
            size: root.total_size,
            files: root.total_files,
            dirs: self.dirs.len() as u64,
            errors: self.errors,
            cloud_files: self.cloud_files,
            cloud_bytes: self.cloud_bytes,
            elapsed_ms: self.elapsed.as_millis(),
            biggest: self.biggest.clone(),
        }
    }

    /// Only paths that were part of the scan are served, so the API cannot
    /// be used to browse the rest of the disk.
    pub fn view(&self, path: &Path) -> Option<DirView> {
        let d = self.dirs.get(path)?;
        let mut entries: Vec<Entry> = d
            .children
            .iter()
            .filter_map(|c| {
                let cd = self.dirs.get(c)?;
                Some(Entry {
                    name: c
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    path: c.display().to_string(),
                    size: cd.total_size,
                    files: cd.total_files,
                    is_dir: true,
                })
            })
            .collect();
        if d.direct_size > 0 {
            entries.push(Entry {
                name: "(files in this folder)".into(),
                path: String::new(),
                size: d.direct_size,
                files: d.direct_files,
                is_dir: false,
            });
        }
        entries.sort_by(|a, b| b.size.cmp(&a.size));
        Some(DirView {
            path: path.display().to_string(),
            size: d.total_size,
            files: d.total_files,
            entries,
        })
    }
}
