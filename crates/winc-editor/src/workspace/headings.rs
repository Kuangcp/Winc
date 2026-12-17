//! 跨文件的 Markdown 标题：在工作区中查找标题，供快速打开里的 `#` 模式使用。
//!
//! [`HeadingScan`] 在后台遍历工作区，只读取 Markdown 文件（按打开文件的规则解码，跳过二进制和
//! 大文件），用 [`crate::navigation::symbols`] 提取其中的标题；结果分批送回界面线程，界面在
//! [`HeadingScan::poll`] 中取走并刷新列表。
//!
//! 已打开且有未保存修改的文档由调用方以 [`HeadingScan::spawn`] 的 `dirty` 传入：扫描使用内存中
//! 的内容，列表中的标题与跳转后编辑区显示的一致；打开但被忽略规则排除在遍历之外的文件同样列出。
//!
//! 远端主机上的目录不支持：不访问磁盘，[`HeadingScan::is_unsupported`] 为真，调用方据此显示
//! 提示。这与快速打开的文件表不同，文件表可以只列出远端的路径，而标题必须读取文件内容。

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

use ropey::Rope;
use winc_search::{Filter, LARGE_FILE, Scope, looks_binary};

use crate::background;
use crate::navigation::symbols::{self, Symbol, SymbolKind};

/// 遍历工作区时保留的文件：与 `winc-syntax` 中 Markdown 的扩展名一致。
const PATTERNS: &str = "*.md, *.markdown, *.mdown, *.mkd, *.mkdn";

/// 每批送回的文件数（个，取自调参）：一批的开销主要是唤醒界面线程，文件较小而数量多时按文件数
/// 分批即可。
const BATCH: usize = 32;

/// 一个文件中的标题。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadingFile {
    /// 文件的完整路径。
    pub path: PathBuf,
    /// 相对工作区根目录的路径（`/` 分隔），用于显示和区分同名文件。
    pub relative: String,
    /// 文件中的标题，按行号从小到大排列。
    pub symbols: Vec<Symbol>,
}

/// 后台每完成一批工作时调用的回调，用来唤醒界面线程。
type Wake = Arc<dyn Fn() + Send + Sync>;

/// 后台送回的一批结果。
struct Batch {
    /// 已经读完的文件中的标题。
    files: Vec<HeadingFile>,
    /// 是否已经遍历完最后一个文件。
    done: bool,
}

/// 工作区中各个 Markdown 文件的标题。
///
/// 收集在后台进行，`poll` 每次取走已经到达的结果；没见过的工作区（远端目录）直接标记为不支持。
#[derive(Default)]
pub struct HeadingScan {
    /// 已经收到的文件，按扫描完成的顺序排列。
    files: Vec<HeadingFile>,
    /// 后台送回结果的通道；读完后为 `None`。
    receiver: Option<Receiver<Batch>>,
    /// 后台线程检查该标志，决定是否提前结束（关闭面板、换了工作区时置位）。
    cancel: Option<Arc<AtomicBool>>,
    /// 是否已经读到最后一个文件。
    done: bool,
    /// 根目录在远端主机上，不支持跨文件收集标题。
    unsupported: bool,
}

impl HeadingScan {
    /// 在后台为 `root` 收集标题，每完成一批调用一次 `wake` 唤醒界面线程。
    ///
    /// `dirty` 是已打开且有未保存修改的文档的路径和内容：其中的文件不读磁盘，被忽略规则排除在
    /// 遍历之外的也照样列出。根目录在远端主机上时不启动后台任务。
    pub fn spawn(
        root: &Path,
        dirty: &[(PathBuf, Rope)],
        wake: impl Fn() + Send + Sync + 'static,
    ) -> HeadingScan {
        let mut scan = HeadingScan::default();
        if winc_backend::is_remote(root) {
            scan.unsupported = true;
            return scan;
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let wake: Wake = Arc::new(wake);
        let root = root.to_path_buf();
        let dirty: HashMap<PathBuf, Rope> = dirty.iter().cloned().collect();
        background::spawn(move || run(&root, dirty, &worker_cancel, &sender, &wake));
        scan.receiver = Some(receiver);
        scan.cancel = Some(cancel);
        scan
    }

    /// 在当前线程为 `root` 收集标题，不启动后台任务（测试用）。
    pub fn collect_now(root: &Path, dirty: &[(PathBuf, Rope)]) -> HeadingScan {
        let mut scan = HeadingScan::default();
        if winc_backend::is_remote(root) {
            scan.unsupported = true;
            return scan;
        }
        let cancel = AtomicBool::new(false);
        let (sender, receiver) = mpsc::channel();
        let wake: Wake = Arc::new(|| {});
        run(
            root,
            dirty.iter().cloned().collect(),
            &cancel,
            &sender,
            &wake,
        );
        drop(sender);
        scan.receiver = Some(receiver);
        scan.poll();
        scan
    }

    /// 取出后台已经送回的结果，有新的标题时返回 `true`。
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        let mut done = false;
        if let Some(receiver) = self.receiver.take() {
            loop {
                match receiver.try_recv() {
                    Ok(batch) => {
                        changed |= !batch.files.is_empty();
                        self.files.extend(batch.files);
                        if batch.done {
                            done = true;
                            break;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    // 后台任务已被取消并退出，不会再有结果。
                    Err(TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
            if !done {
                self.receiver = Some(receiver);
            }
        }
        if done {
            self.done = true;
        }
        changed
    }

    /// 已经收集到的文件，按扫描完成的顺序排列（不是按路径排序）。
    pub fn files(&self) -> &[HeadingFile] {
        &self.files
    }

    /// 已经收集到的标题数（个）。
    pub fn len(&self) -> usize {
        self.files.iter().map(|file| file.symbols.len()).sum()
    }

    /// 是否还没有任何标题。
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// 是否还在遍历和读取文件。
    pub fn is_running(&self) -> bool {
        !self.done && self.receiver.is_some()
    }

    /// 根目录是否在远端主机上、因而不支持跨文件收集标题。
    pub fn is_unsupported(&self) -> bool {
        self.unsupported
    }
}

impl Drop for HeadingScan {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// 在后台遍历 `root`，把标题分批送回 `sender`；`cancel` 置位或接收方关闭后提前结束。
fn run(
    root: &Path,
    dirty: HashMap<PathBuf, Rope>,
    cancel: &AtomicBool,
    sender: &Sender<Batch>,
    wake: &Wake,
) {
    let Ok(filter) = Filter::new(root, PATTERNS, "") else {
        send(
            sender,
            wake,
            Batch {
                files: Vec::new(),
                done: true,
            },
        );
        return;
    };
    let scope = Scope::Tree {
        dirs: vec![root.to_path_buf()],
        filter,
        ignored: false,
    };
    let mut batch: Vec<HeadingFile> = Vec::with_capacity(BATCH);
    let mut walked: HashSet<PathBuf> = HashSet::new();
    for path in scope.paths(cancel) {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if !walked.insert(path.clone()) {
            continue;
        }
        if let Some(file) = heading_file(root, &path, dirty.get(&path))
            && !push(sender, wake, &mut batch, file)
        {
            return;
        }
    }
    // 打开的文件可能被忽略规则排除在遍历之外，其中的标题同样列出。已经读过的文件以内存中的
    // 内容为准，不再重复。
    for (path, rope) in &dirty {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        if walked.contains(path) || !path.starts_with(root) {
            continue;
        }
        if let Some(file) = heading_file(root, path, Some(rope))
            && !push(sender, wake, &mut batch, file)
        {
            return;
        }
    }
    send(
        sender,
        wake,
        Batch {
            files: batch,
            done: true,
        },
    );
}

/// 把 `file` 放进 `batch`，攒够一批就送回；接收方已关闭时返回 `false`。
fn push(
    sender: &Sender<Batch>,
    wake: &Wake,
    batch: &mut Vec<HeadingFile>,
    file: HeadingFile,
) -> bool {
    batch.push(file);
    if batch.len() < BATCH {
        return true;
    }
    let files = std::mem::replace(batch, Vec::with_capacity(BATCH));
    if sender.send(Batch { files, done: false }).is_err() {
        return false;
    }
    wake();
    true
}

/// 送回最后一批；接收方已关闭时什么也不做。
fn send(sender: &Sender<Batch>, wake: &Wake, batch: Batch) {
    if sender.send(batch).is_ok() {
        wake();
    }
}

/// 返回 `path` 中的标题；没有标题、无法读取或不是文本时返回 `None`。
///
/// `dirty` 是该文件未保存的内容；为 `None` 时按打开文件的规则从磁盘读取。
fn heading_file(root: &Path, path: &Path, dirty: Option<&Rope>) -> Option<HeadingFile> {
    let relative = winc_search::slashed(path.strip_prefix(root).ok()?)?;
    let name = path.file_name()?.to_str()?;
    let text = match dirty {
        Some(rope) => rope.clone(),
        None => read(path)?,
    };
    let mut symbols = symbols::symbols(&text, winc_syntax::detect(name));
    symbols.retain(|symbol| symbol.kind == SymbolKind::Heading);
    if symbols.is_empty() {
        return None;
    }
    Some(HeadingFile {
        path: path.to_path_buf(),
        relative,
        symbols,
    })
}

/// 读入 `path` 的全文，规则与打开文件相同：跳过二进制和大文件，按识别出的编码解码。
fn read(path: &Path) -> Option<Rope> {
    let mut opened = winc_backend::fs::open(path, 0).ok()?;
    if !opened.metadata.is_file() || opened.metadata.len > LARGE_FILE {
        return None;
    }
    let mut bytes = Vec::with_capacity(opened.metadata.len as usize);
    opened.reader().ok()?.read_to_end(&mut bytes).ok()?;
    if looks_binary(&bytes) {
        return None;
    }
    Some(Rope::from_str(&winc_search::text::decode(&bytes).text))
}

#[cfg(test)]
mod tests;
