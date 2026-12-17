//! 跨文件的 Markdown 标题：快速打开中输入 `#` 时列出工作区中各个文件的标题。
//!
//! 扫描在后台进行（见 [`winc_editor::HeadingScan`]），这里维护列表：把陆续到达的文件并入行，
//! 按输入筛选和打分，回车时打开目标文件并跳到标题（见 [`App::headings_accept`]）。
//!
//! 扫描在第一次输入 `#` 时开始，离开这一模式或关闭面板时取消。目录中的变化使正在列出的标题
//! 失效（见 [`App::headings_touched`]），下次刷新时重新扫描。远端目录不支持：不扫描，列表只
//! 显示提示；删掉 `#` 即回到文件搜索。

use std::path::{Path, PathBuf};

use ropey::Rope;
use winc_editor::symbols::Symbol;
use winc_editor::{HeadingFile, HeadingScan};

use super::*;

/// 快速打开中输入 `#` 时列出的各文件标题。
pub struct HeadingList {
    /// 扫描所属的工作区根目录：工作区换了以后重新扫描。
    root: PathBuf,
    /// 后台扫描，结果分批到达。
    scan: HeadingScan,
    /// 已经并入 `rows` 的文件数。
    merged: usize,
    /// 列表的行：文件在 [`HeadingScan::files`] 中的序号和文件中的符号序号。
    rows: Vec<(u32, u32)>,
    /// 是否已经在扫描结束后按路径排过序。
    sorted: bool,
}

impl HeadingList {
    fn new(root: PathBuf, scan: HeadingScan) -> HeadingList {
        HeadingList {
            root,
            scan,
            merged: 0,
            rows: Vec::new(),
            sorted: false,
        }
    }

    /// 取走后台上已经到达的批次，把新文件中的标题并入行；扫描结束时按路径排序一次。
    fn sync(&mut self) {
        self.scan.poll();
        let files = self.scan.files();
        if self.merged < files.len() {
            for (index, file) in files.iter().enumerate().skip(self.merged) {
                let index = index as u32;
                self.rows
                    .extend((0..file.symbols.len()).map(|symbol| (index, symbol as u32)));
            }
            self.merged = files.len();
        }
        if !self.sorted && !self.scan.is_running() {
            self.sort();
            self.sorted = true;
        }
    }

    /// 扫描完成后按相对路径、行号排列，空的查询和各文件的标题按文件顺序排列。
    fn sort(&mut self) {
        let files = self.scan.files();
        let mut rows = std::mem::take(&mut self.rows);
        rows.sort_by(|&(file, symbol), &(other, other_symbol)| {
            let (file, other) = (&files[file as usize], &files[other as usize]);
            (file.relative.as_str(), file.symbols[symbol as usize].line).cmp(&(
                other.relative.as_str(),
                other.symbols[other_symbol as usize].line,
            ))
        });
        self.rows = rows;
    }

    /// 返回第 `row` 行（`Picker::hits` 中的下标）所属的文件和其中的标题。
    pub fn heading(&self, row: usize) -> Option<(&HeadingFile, &Symbol)> {
        let &(file, symbol) = self.rows.get(row)?;
        let file = self.scan.files().get(file as usize)?;
        Some((file, file.symbols.get(symbol as usize)?))
    }

    /// 已经并入的行数（个），即每个标题一行。
    fn len(&self) -> usize {
        self.rows.len()
    }

    /// 是否还在读取文件。
    pub fn is_running(&self) -> bool {
        self.scan.is_running()
    }

    /// 根目录是否在远端主机上、因而不支持跨文件收集标题。
    pub fn is_unsupported(&self) -> bool {
        self.scan.is_unsupported()
    }

    /// 是否还没有列出任何标题。
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

impl App {
    /// 是否正在列出跨文件的 Markdown 标题：快速打开的输入框以 `#` 开头。
    pub(crate) fn picker_lists_headings(&self) -> bool {
        self.picker_in_text_mode() && self.overlays.picker.input.text().starts_with('#')
    }

    /// 按当前查询刷新跨文件的标题列表。
    ///
    /// 第一次进入（或工作区换了）时开始后台扫描；查询为空时保持文件中的顺序，否则按标题名的
    /// 匹配度排序，匹配度相同时保持文件中的顺序。
    pub(in crate::app) fn headings_refresh(&mut self) {
        let Some(root) = self.editor.root().map(Path::to_path_buf) else {
            self.overlays.picker.headings = None;
            self.overlays.picker.hits.clear();
            return;
        };
        if self
            .overlays
            .picker
            .headings
            .as_ref()
            .is_none_or(|list| list.root != root)
        {
            let scan = self.heading_scan(&root);
            self.overlays.picker.headings = Some(HeadingList::new(root, scan));
        }
        let needle =
            input::palette::needle(self.overlays.picker.input.text().trim_start_matches('#'));
        let hits = {
            let Some(list) = self.overlays.picker.headings.as_mut() else {
                return;
            };
            list.sync();
            let mut scored: Vec<(u32, usize)> = Vec::new();
            for row in 0..list.len() {
                let Some((_, symbol)) = list.heading(row) else {
                    continue;
                };
                let score = if needle.is_empty() {
                    0
                } else {
                    // 先按不分配内存的规则跳过不匹配的标题，只为命中的计算得分。
                    if !matches(&needle, &symbol.name) {
                        continue;
                    }
                    input::palette::rate(&needle, &symbol.name).unwrap_or(0)
                };
                scored.push((score, row));
            }
            // 得分相同时保持文件中的顺序（`sort` 是稳定的）。
            if !needle.is_empty() {
                scored.sort_unstable();
            }
            scored.into_iter().map(|(_, row)| row).collect()
        };
        self.overlays.picker.hits = hits;
        if self.overlays.picker.selected >= self.overlays.picker.hits.len() {
            self.overlays.picker.selected = self.overlays.picker.hits.len().saturating_sub(1);
        }
    }

    /// 后台扫完一批文件后调用：把新结果并入列表，保持选中的标题不变。
    pub(in crate::app) fn headings_polled(&mut self) {
        if self.overlays.picker.headings.is_none()
            || !self.overlays.picker.open
            || !self.picker_lists_headings()
        {
            return;
        }
        let selected = self.selected_heading_key();
        self.headings_refresh();
        if let Some((path, line, col)) = selected
            && let Some(at) = self.heading_at(&path, line, col)
        {
            self.overlays.picker.selected = at;
            self.picker_reveal();
        }
        self.request_redraw();
    }

    /// 跳转到选中的标题并选中它的名字，同时关闭面板。
    pub(in crate::app) fn headings_accept(&mut self) {
        let Some((file, symbol)) = self.selected_heading() else {
            return;
        };
        let (path, line, col) = (file.path.clone(), symbol.line, symbol.col);
        let len = symbol.name.chars().count();
        // 先清空列表，使关闭面板时不再触发扫描的清理。
        self.overlays.picker.headings = None;
        self.close_picker();
        self.open_path_then(&path, move |app| app.jump_to(line, col, len));
    }

    /// 目录中的变化可能改变了 Markdown 标题：放下正在列出的结果，下次刷新时重新扫描。
    pub(in crate::app) fn headings_touched(&mut self, changes: &winc_editor::Changes) {
        let Some(list) = self.overlays.picker.headings.as_ref() else {
            return;
        };
        let touched = changes.rescan
            || (changes.paths.iter()).any(|path| path.starts_with(&list.root) && is_markdown(path));
        if touched {
            self.overlays.picker.headings = None;
            if self.overlays.picker.open && self.picker_lists_headings() {
                self.picker_refresh();
            }
        }
    }

    /// 在后台为 `root` 收集标题；测试中没有事件循环，在当前线程收集。
    fn heading_scan(&self, root: &Path) -> HeadingScan {
        let dirty: Vec<(PathBuf, Rope)> = (self.editor.documents.iter())
            .filter(|doc| doc.is_dirty())
            .filter_map(|doc| Some((doc.path.clone()?, doc.text().rope()?.clone())))
            .collect();
        match self.link.proxy.clone() {
            Some(proxy) => HeadingScan::spawn(root, &dirty, move || {
                let _ = proxy.send_event(UserEvent::Headings);
            }),
            None => HeadingScan::collect_now(root, &dirty),
        }
    }

    /// 返回选中的标题所属的文件和标题。
    fn selected_heading(&self) -> Option<(&HeadingFile, &Symbol)> {
        let list = self.overlays.picker.headings.as_ref()?;
        let row = *self
            .overlays
            .picker
            .hits
            .get(self.overlays.picker.selected)?;
        list.heading(row)
    }

    /// 返回选中标题的位置：文件路径、行号和列号，用于在结果增加后仍选中它。
    fn selected_heading_key(&self) -> Option<(PathBuf, usize, usize)> {
        let (file, symbol) = self.selected_heading()?;
        Some((file.path.clone(), symbol.line, symbol.col))
    }

    /// 返回 `path` 中第 `line` 行第 `col` 列的标题在 `Picker::hits` 中的序号。
    fn heading_at(&self, path: &Path, line: usize, col: usize) -> Option<usize> {
        let list = self.overlays.picker.headings.as_ref()?;
        (self.overlays.picker.hits.iter()).position(|&row| {
            list.heading(row).is_some_and(|(file, symbol)| {
                file.path == path && symbol.line == line && symbol.col == col
            })
        })
    }
}

/// `needle` 的字符是否按顺序出现在 `text` 中（去空白、按小写比较）。
///
/// 与 [`input::palette::rate`] 的判断一致，只是不分配内存：先跳过明显不匹配的标题，不必为每一个
/// 都生成一份小写副本。
fn matches(needle: &[char], text: &str) -> bool {
    let mut chars = (text.chars())
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase);
    (needle.iter()).all(|&want| chars.by_ref().any(|c| c == want))
}

/// `path` 是否是 Markdown 文件（与扫描时的扩展名一致，不区分大小写）。
fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "md" | "markdown" | "mdown" | "mkd" | "mkdn"
            )
        })
}
