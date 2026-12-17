//! 快速打开面板（⌘P）的测试：匹配与排序、最近打开、选区预填、`文件:行:列` 跳转、选中项的移动、
//! 滚动、滚动条与卡片高度动画。

use super::*;

/// 选中的是只在最近打开中的文件（被忽略）时后台换了文件表：换表以后仍选中它，回车打开的
/// 还是它。
#[test]
fn rewalking_keeps_a_selected_history_only_file() {
    let dir = sample_folder("picker-rewalk-history");
    let project = dir.join("workspace");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join(".gitignore"), ".env*\n").unwrap();
    std::fs::write(project.join(".env"), "").unwrap();
    for name in ["env.txt", "envoy.txt", "venv.txt"] {
        std::fs::write(project.join(name), "").unwrap();
    }
    let mut app = app_with(&project, false);
    let root = app.editor.root().unwrap().to_path_buf();
    app.open_path(&root.join(".env"));
    app.close_tab(app.editor.active.unwrap());
    app.open_picker();
    app.overlays.picker.input.set_text("env");
    app.picker_refresh();
    let picker = &app.overlays.picker;
    let selected = (picker.hits.iter())
        .position(|&i| picker.index.absolute(i).as_deref() == Some(root.join(".env").as_path()))
        .unwrap();
    app.overlays.picker.selected = selected;

    app.overlays.picker.index.refresh();
    for _ in 0..500 {
        app.picker_indexed();
        if app.overlays.picker.index.is_ready() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(app.overlays.picker.index.is_ready());
    let picker = &app.overlays.picker;
    let chosen = picker.hits.get(picker.selected).copied();
    let path = chosen.and_then(|i| picker.index.absolute(i));
    assert_eq!(path.as_deref(), Some(root.join(".env").as_path()));
    app.picker_accept();
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_deref(), Some(root.join(".env").as_path()));
    let _ = std::fs::remove_dir_all(&dir);
}

/// 输入 `#` 后列出工作区中各个 Markdown 文件的标题：查询按标题名筛选，回车打开目标文件并
/// 跳到标题所在行、选中标题的名字。
#[test]
fn heading_mode_lists_and_opens_headings_in_other_files() {
    let dir = sample_folder("picker-headings");
    let project = dir.join("workspace");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(project.join("docs")).unwrap();
    std::fs::write(project.join("a.md"), "# Alpha\n\n## Beta\n").unwrap();
    std::fs::write(project.join("docs/b.md"), "# Gamma\n").unwrap();
    let mut app = app_with(&project, false);

    app.open_picker();
    app.overlays.picker.input.set_text("#");
    app.picker_refresh();
    assert_eq!(app.overlays.picker.hits.len(), 3);
    // 画一帧：列表的绘制与几何也要能走通。
    paint(&mut app);

    app.overlays.picker.input.set_text("# beta");
    app.picker_refresh();
    assert_eq!(app.overlays.picker.hits.len(), 1);
    app.picker_accept();
    assert!(!app.overlays.picker.open);

    for _ in 0..500 {
        app.poll_loads();
        app.run_when_loaded();
        if app.editor.active().is_some_and(|doc| !doc.is_pending()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let doc = app.editor.active().unwrap();
    assert_eq!(doc.path.as_deref(), Some(project.join("a.md").as_path()));
    assert_eq!(doc.text().pos_to_line_col(doc.selection.from()), (2, 3));
    assert_eq!(doc.selection.to() - doc.selection.from(), 4);

    let _ = std::fs::remove_dir_all(&dir);
}
