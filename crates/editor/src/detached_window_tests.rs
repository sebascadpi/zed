use crate::{
    Editor, EditorMode,
    editor_tests::{init_test, update_test_editor_settings},
};
use fs::FakeFs;
use gpui::{AppContext as _, TestAppContext};
use language::CursorShape;
use multi_buffer::MultiBuffer;
use project::Project;
use util::path;
use workspace::MultiWorkspace;

#[gpui::test]
async fn test_detached_editor_follows_settings_after_source_window_closes(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    fs.insert_file(path!("/file.rs"), b"one\ntwo\n".to_vec())
        .await;
    let project = Project::test(fs, [path!("/file.rs").as_ref()], cx).await;
    let source_window =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let source_workspace = source_window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/file.rs"), cx)
        })
        .await
        .unwrap();
    cx.update_window(source_window.into(), |_, window, cx| {
        let multi_buffer = cx.new(|cx| MultiBuffer::singleton(buffer.clone(), cx));
        let editor = cx.new(|cx| {
            Editor::new(
                EditorMode::full(),
                multi_buffer,
                Some(project.clone()),
                window,
                cx,
            )
        });
        source_workspace.update(cx, |workspace, cx| {
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(source_window.into(), |_, window, cx| {
        source_workspace.update(cx, |workspace, cx| {
            workspace.move_active_item_to_new_window(window, cx);
        });
    })
    .unwrap();
    cx.run_until_parked();

    let detached_editor = cx
        .update(|cx| cx.windows())
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .find(|window| window.window_id() != source_window.window_id())
        .and_then(|window| {
            window
                .read_with(cx, |multi_workspace, cx| {
                    multi_workspace
                        .workspace()
                        .read(cx)
                        .active_item(cx)?
                        .downcast::<Editor>()
                })
                .ok()
                .flatten()
        })
        .expect("the detached window should hold the editor");

    source_window
        .update(cx, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    update_test_editor_settings(cx, &|settings| {
        settings.cursor_shape = Some(settings::CursorShape::Underline);
    });
    cx.run_until_parked();

    detached_editor.read_with(cx, |editor, _| {
        assert_eq!(editor.cursor_shape(), CursorShape::Underline);
    });
}
