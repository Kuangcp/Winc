//! 跨文件标题扫描的测试：只收 Markdown、层级与位置、围栏代码块、忽略规则、未保存的文档、
//! 编码与二进制、大文件，以及后台分批送达。

use std::path::Path;
use std::time::{Duration, Instant};

use super::*;

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// 扫描 `root`，按相对路径排好，返回每个文件及其中的标题名。
fn scan(root: &Path, dirty: &[(PathBuf, Rope)]) -> Vec<(String, Vec<String>)> {
    let scan = HeadingScan::collect_now(root, dirty);
    let mut files: Vec<(String, Vec<String>)> = (scan.files().iter())
        .map(|file| {
            let names = (file.symbols.iter()).map(|s| s.name.clone()).collect();
            (file.relative.clone(), names)
        })
        .collect();
    files.sort();
    files
}

#[test]
fn collects_headings_from_markdown_files_only() {
    let root = crate::test_util::scratch("headings-collect");
    write(&root, "a.md", "# Top\n\ntext\n\n## Sub\n");
    write(&root, "docs/b.markdown", "# Doc\n");
    write(&root, "notes.txt", "# Not markdown\n");
    write(&root, "code.rs", "// # not a heading\n");
    assert_eq!(
        scan(&root, &[]),
        vec![
            ("a.md".to_owned(), vec!["Top".into(), "Sub".into()]),
            ("docs/b.markdown".to_owned(), vec!["Doc".into()]),
        ]
    );
}

/// 层级、上级标题、行号、列号和标题级别都来自文件中的位置，跳转到的是同一行。
#[test]
fn records_level_position_and_parent() {
    let root = crate::test_util::scratch("headings-position");
    write(&root, "a.md", "# Top\n\n### Deep\n\n#### Deeper\n");
    let scan = HeadingScan::collect_now(&root, &[]);
    let symbols = &scan.files()[0].symbols;
    assert_eq!(symbols.len(), 3);

    let top = &symbols[0];
    assert_eq!((top.line, top.col), (0, 2));
    assert_eq!((top.heading, top.depth), (1, 0));
    assert_eq!(top.container, None);

    let deep = &symbols[1];
    assert_eq!((deep.line, deep.col), (2, 4));
    assert_eq!((deep.heading, deep.depth), (3, 1));
    assert_eq!(deep.container.as_deref(), Some("Top"));

    let deeper = &symbols[2];
    assert_eq!((deeper.heading, deeper.depth), (4, 2));
    assert_eq!(deeper.container.as_deref(), Some("Deep"));
}

#[test]
fn skips_headings_in_fenced_code_blocks() {
    let root = crate::test_util::scratch("headings-fence");
    write(
        &root,
        "a.md",
        "# Real\n\n```sh\n# not a heading\n```\n\n# After\n",
    );
    assert_eq!(
        scan(&root, &[]),
        vec![("a.md".into(), vec!["Real".into(), "After".into()])]
    );
}

#[test]
fn respects_ignore_rules() {
    let root = crate::test_util::scratch("headings-ignore");
    write(&root, ".gitignore", "drafts/\nsecret.md\n");
    write(&root, "drafts/x.md", "# Draft\n");
    write(&root, "secret.md", "# Secret\n");
    write(&root, "docs/kept.md", "# Kept\n");
    assert_eq!(
        scan(&root, &[]),
        vec![("docs/kept.md".to_owned(), vec!["Kept".into()])]
    );
}

#[test]
fn prefers_unsaved_documents() {
    let root = crate::test_util::scratch("headings-dirty");
    write(&root, "a.md", "# On disk\n");
    let path = root.join("a.md");
    let dirty = [(path, Rope::from_str("# In editor\n"))];
    assert_eq!(
        scan(&root, &dirty),
        vec![("a.md".to_owned(), vec!["In editor".into()])]
    );
}

/// 被忽略规则排除在遍历之外、但已经打开的文件同样列出，否则跳转后找不到的标题会从列表中消失。
#[test]
fn includes_open_files_outside_the_walk() {
    let root = crate::test_util::scratch("headings-open-ignored");
    write(&root, ".gitignore", "notes.md\n");
    write(&root, "notes.md", "# Old\n");
    let path = root.join("notes.md");
    let dirty = [(path, Rope::from_str("# Draft\n"))];
    assert_eq!(
        scan(&root, &dirty),
        vec![("notes.md".to_owned(), vec!["Draft".into()])]
    );
}

/// 解码规则与打开文件相同：带 BOM 的 UTF-16 文件也能读出标题；二进制文件跳过。
#[test]
fn decodes_utf16_and_skips_binary() {
    let root = crate::test_util::scratch("headings-encoding");
    let mut wide = vec![0xFF, 0xFE];
    for unit in "# 宽字符\n".encode_utf16() {
        wide.extend_from_slice(&unit.to_le_bytes());
    }
    std::fs::write(root.join("wide.md"), &wide).unwrap();
    std::fs::write(root.join("binary.md"), b"# bin\0ary\n").unwrap();
    assert_eq!(
        scan(&root, &[]),
        vec![("wide.md".to_owned(), vec!["宽字符".into()])]
    );
}

/// 超过大文件下限的文件与 `@` 一样不提取符号，不必读入内存。
#[test]
fn skips_large_files() {
    let root = crate::test_util::scratch("headings-large");
    let path = root.join("huge.md");
    std::fs::File::create(&path)
        .unwrap()
        .set_len(LARGE_FILE + 1)
        .unwrap();
    write(&root, "small.md", "# Small\n");
    assert_eq!(
        scan(&root, &[]),
        vec![("small.md".to_owned(), vec!["Small".into()])]
    );
}

#[cfg(unix)]
#[test]
fn remote_root_is_unsupported() {
    let root = Path::new("/dev/null/winc-remote:host/tmp");
    let scan = HeadingScan::collect_now(root, &[]);
    assert!(scan.is_unsupported());
    assert!(!scan.is_running());
    assert!(scan.is_empty());
    let scan = HeadingScan::spawn(root, &[], || {});
    assert!(scan.is_unsupported());
    assert!(!scan.is_running());
}

/// 后台扫描分批送回结果，读完最后一个文件后不再是运行状态；界面每次 `poll` 只取已到达的部分。
#[test]
fn streams_results_until_done() {
    let root = crate::test_util::scratch("headings-stream");
    for i in 0..40 {
        write(&root, &format!("f{i:02}.md"), &format!("# H{i}\n"));
    }
    let mut scan = HeadingScan::spawn(&root, &[], || {});
    let deadline = Instant::now() + Duration::from_secs(10);
    while scan.is_running() && Instant::now() < deadline {
        scan.poll();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!scan.is_running(), "后台扫描没有在时限内结束");
    // 最后一批可能还在通道里，再取一次。
    scan.poll();
    assert_eq!(scan.files().len(), 40);
    assert_eq!(scan.len(), 40);
    assert!(!scan.is_empty());
}

#[test]
fn empty_workspace_has_no_headings() {
    let root = crate::test_util::scratch("headings-empty");
    write(&root, "readme.txt", "no headings\n");
    let scan = HeadingScan::collect_now(&root, &[]);
    assert!(scan.is_empty());
    assert_eq!(scan.len(), 0);
    assert!(!scan.is_running());
}
