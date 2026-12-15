use anyhow::Context as _;
use gpui::{
    Action, App, AppContext as _, Context, Entity, Focusable as _, TaskExt as _, Window,
    WindowHandle, actions,
};
use schemars::JsonSchema;
use serde::Deserialize;
use settings::Settings as _;
use util::ResultExt as _;

use crate::{
    CloseWindow, MoveItemToPaneInDirection, MultiWorkspace, SplitDirection, Workspace,
    WorkspaceSettings,
};

actions!(
    workspace,
    [
        /// Moves the active item into a new window that shares the current project.
        MoveActiveItemToNewWindow,
    ]
);

/// Activates the pane in the given direction or, when no pane is left that way,
/// the window of the same project on that side.
#[derive(Clone, Deserialize, PartialEq, JsonSchema, Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct ActivatePaneOrWindowInDirection {
    pub direction: SplitDirection,
}

/// Moves the active item to the pane in the given direction or, when no pane is left
/// that way, to the window of the same project on that side, opening one if needed.
#[derive(Clone, Deserialize, PartialEq, JsonSchema, Action)]
#[action(namespace = workspace)]
#[serde(deny_unknown_fields)]
pub struct MoveItemToPaneOrWindowInDirection {
    pub direction: SplitDirection,
    #[serde(default = "util::serde::default_true")]
    pub focus: bool,
    #[serde(default)]
    pub clone: bool,
}

#[derive(Clone)]
pub(crate) struct ProjectWindow {
    window: WindowHandle<MultiWorkspace>,
    workspace: Entity<Workspace>,
}

impl ProjectWindow {
    fn focus(&self, cx: &mut App) {
        let project_window = self.clone();
        cx.defer(move |cx| {
            project_window
                .window
                .update(cx, |_, window, cx| {
                    window.activate_window();
                    project_window.workspace.update(cx, |workspace, cx| {
                        workspace.focus_center_pane(window, cx);
                    });
                })
                .log_err();
        });
    }
}

impl Workspace {
    pub fn is_detached_window(&self) -> bool {
        self.is_detached
    }

    fn center_has_focus(&self, window: &Window, cx: &App) -> bool {
        let dock_has_focus = self
            .all_docks()
            .into_iter()
            .any(|dock| dock.focus_handle(cx).contains_focused(window, cx));
        let sidebar_has_focus = self
            .sidebar_focus_handle
            .as_ref()
            .is_some_and(|handle| handle.contains_focused(window, cx));
        !dock_has_focus && !sidebar_has_focus
    }

    fn project_window_in_direction(
        &self,
        direction: SplitDirection,
        window: &Window,
        cx: &App,
    ) -> Option<ProjectWindow> {
        let own_order = self.window_order;
        let siblings = self.sibling_project_windows(window, cx).into_iter();
        let (_, project_window) = match direction {
            SplitDirection::Left => siblings
                .filter(|(order, _)| *order < own_order)
                .max_by_key(|(order, _)| *order),
            SplitDirection::Right => siblings
                .filter(|(order, _)| *order > own_order)
                .min_by_key(|(order, _)| *order),
            SplitDirection::Up | SplitDirection::Down => None,
        }?;
        Some(project_window)
    }

    fn sibling_project_windows(&self, window: &Window, cx: &App) -> Vec<(i64, ProjectWindow)> {
        let own_window_id = window.window_handle().window_id();
        cx.windows()
            .into_iter()
            .filter(|handle| handle.window_id() != own_window_id)
            .filter_map(|handle| handle.downcast::<MultiWorkspace>())
            .filter_map(|handle| {
                let workspace = handle.read(cx).ok()?.workspace().clone();
                let sibling = workspace.read(cx);
                let shares_project = sibling.project == self.project;
                shares_project.then(|| {
                    (
                        sibling.window_order,
                        ProjectWindow {
                            window: handle,
                            workspace: workspace.clone(),
                        },
                    )
                })
            })
            .collect()
    }

    pub fn activate_pane_or_window_in_direction(
        &mut self,
        direction: SplitDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let leaves_center = self.center_has_focus(window, cx)
            && self.find_pane_in_direction(direction, cx).is_none();
        if leaves_center
            && let Some(project_window) = self.project_window_in_direction(direction, window, cx)
        {
            project_window.focus(cx);
            return;
        }
        self.activate_pane_in_direction(direction, window, cx);
    }

    pub fn move_item_to_pane_or_window_in_direction(
        &mut self,
        action: &MoveItemToPaneOrWindowInDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_horizontal = matches!(
            action.direction,
            SplitDirection::Left | SplitDirection::Right
        );
        let has_pane_in_direction = self.find_pane_in_direction(action.direction, cx).is_some();
        if has_pane_in_direction || !is_horizontal {
            let pane_action = MoveItemToPaneInDirection {
                direction: action.direction,
                focus: action.focus,
                clone: action.clone,
            };
            self.move_item_to_pane_in_direction(&pane_action, window, cx);
            return;
        }

        if let Some(project_window) = self.project_window_in_direction(action.direction, window, cx)
        {
            self.transfer_active_item_to_window(
                project_window,
                action.focus,
                action.clone,
                window,
                cx,
            );
            return;
        }

        let item_count: usize = self
            .panes
            .iter()
            .map(|pane| pane.read(cx).items_len())
            .sum();
        let would_empty_window = item_count < 2 && !action.clone;
        if would_empty_window {
            return;
        }
        let order = match action.direction {
            SplitDirection::Left => self.window_order - 1,
            _ => self.window_order + 1,
        };
        self.open_project_window(order, action.focus, action.clone, window, cx);
    }

    pub fn move_active_item_to_new_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rightmost_order = self
            .sibling_project_windows(window, cx)
            .iter()
            .map(|(order, _)| *order)
            .chain([self.window_order])
            .max()
            .unwrap_or_default();
        self.open_project_window(rightmost_order + 1, true, false, window, cx);
    }

    fn open_project_window(
        &mut self,
        order: i64,
        focus: bool,
        keep_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let can_move_item = self
            .active_pane
            .read(cx)
            .active_item()
            .is_some_and(|item| item.can_split(cx));
        if !can_move_item {
            log::warn!("the active item cannot be cloned into another window");
            return;
        }

        let project = self.project.clone();
        let app_state = self.app_state.clone();
        cx.spawn_in(window, async move |source_workspace, cx| {
            let new_window = cx
                .update(|_, cx| {
                    let window_options = (app_state.build_window_options)(None, cx);
                    cx.open_window(window_options, move |window, cx| {
                        let workspace = cx.new(|cx| {
                            let mut workspace =
                                Workspace::new(None, project, app_state, window, cx);
                            workspace.window_order = order;
                            workspace.is_detached = true;
                            for dock in workspace.all_docks() {
                                dock.update(cx, |dock, _| dock.keep_starting_panels_closed());
                            }
                            workspace
                        });
                        cx.new(|cx| MultiWorkspace::new(workspace, window, cx))
                    })
                })?
                .await
                .context("opening a window for the detached item")?;
            let new_workspace = new_window.update(cx, |multi_workspace, window, cx| {
                if multi_workspace.sidebar_open() {
                    multi_workspace.close_sidebar(window, cx);
                }
                window.activate_window();
                multi_workspace.workspace().clone()
            })?;
            let project_window = ProjectWindow {
                window: new_window,
                workspace: new_workspace,
            };
            source_workspace.update_in(cx, |workspace, window, cx| {
                workspace.transfer_active_item_to_window(
                    project_window,
                    focus,
                    keep_source,
                    window,
                    cx,
                );
            })
        })
        .detach_and_log_err(cx);
    }

    fn transfer_active_item_to_window(
        &mut self,
        target: ProjectWindow,
        focus: bool,
        keep_source: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source_pane = self.active_pane.clone();
        let Some(item) = source_pane.read(cx).active_item() else {
            return;
        };
        if !item.can_split(cx) {
            log::warn!("the active item cannot be cloned into another window");
            return;
        }

        let item_id = item.item_id();
        let target_database_id = target.workspace.read(cx).database_id();
        let Some(clone_task) = target
            .window
            .update(cx, |_, target_window, cx| {
                item.clone_on_split(target_database_id, target_window, cx)
            })
            .log_err()
        else {
            return;
        };

        cx.spawn_in(window, async move |source_workspace, cx| {
            let clone = clone_task
                .await
                .context("cloning the item into the target window")?;
            target.window.update(cx, |_, target_window, cx| {
                let target_pane = target.workspace.read(cx).active_pane().clone();
                target_pane.update(cx, |pane, cx| {
                    pane.add_item(clone, focus, focus, None, target_window, cx);
                });
                if focus {
                    target_window.activate_window();
                }
            })?;
            if keep_source {
                return anyhow::Ok(());
            }
            source_workspace.update_in(cx, |_, window, cx| {
                source_pane.update(cx, |pane, cx| {
                    pane.remove_item(item_id, false, true, window, cx);
                });
            })
        })
        .detach_and_log_err(cx);
    }

    pub(crate) fn close_if_detached_and_empty(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let closes_when_empty = WorkspaceSettings::get_global(cx)
            .detached_windows
            .close_when_empty;
        if !self.is_detached || !closes_when_empty || self.closing_detached_window {
            return;
        }
        cx.defer_in(window, |workspace, window, cx| {
            let is_empty = workspace
                .panes
                .iter()
                .all(|pane| pane.read(cx).items_len() == 0);
            if is_empty && !workspace.closing_detached_window {
                workspace.closing_detached_window = true;
                window.dispatch_action(Box::new(CloseWindow), cx);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CloseActiveItem, DockPosition, dock::test::TestPanel, item::test::TestItem,
        tests::init_test,
    };
    use fs::FakeFs;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use project::Project;
    use serde_json::json;
    use settings::SettingsStore;

    struct TestWindow {
        handle: WindowHandle<MultiWorkspace>,
        workspace: Entity<Workspace>,
    }

    impl TestWindow {
        fn from_handle(handle: WindowHandle<MultiWorkspace>, cx: &mut TestAppContext) -> Self {
            let workspace = handle
                .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
                .unwrap();
            TestWindow { handle, workspace }
        }

        fn labels(&self, cx: &mut TestAppContext) -> Vec<String> {
            self.workspace.read_with(cx, |workspace, cx| {
                workspace
                    .panes()
                    .iter()
                    .flat_map(|pane| pane.read(cx).items())
                    .filter_map(|item| item.downcast::<TestItem>())
                    .map(|item| item.read(cx).label.clone())
                    .collect()
            })
        }

        fn add_item(&self, label: &str, dirty: bool, cx: &mut TestAppContext) {
            let item = cx.new(|cx| TestItem::new(cx).with_label(label).with_dirty(dirty));
            self.update_workspace(cx, |workspace, window, cx| {
                workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
            });
        }

        fn update_workspace(
            &self,
            cx: &mut TestAppContext,
            update: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
        ) {
            let workspace = self.workspace.clone();
            cx.update_window(self.handle.into(), |_, window, cx| {
                workspace.update(cx, |workspace, cx| update(workspace, window, cx));
            })
            .unwrap();
            cx.run_until_parked();
        }

        fn order(&self, cx: &mut TestAppContext) -> i64 {
            self.workspace
                .read_with(cx, |workspace, _| workspace.window_order)
        }

        fn is_open(&self, cx: &mut TestAppContext) -> bool {
            let window_id = self.handle.window_id();
            cx.update(|cx| {
                cx.windows()
                    .iter()
                    .any(|window| window.window_id() == window_id)
            })
        }

        fn is_active(&self, cx: &mut TestAppContext) -> bool {
            let window_id = self.handle.window_id();
            cx.update(|cx| cx.active_window().map(|window| window.window_id()) == Some(window_id))
        }

        fn activate(&self, direction: SplitDirection, cx: &mut TestAppContext) {
            self.update_workspace(cx, |workspace, window, cx| {
                workspace.focus_center_pane(window, cx);
                workspace.activate_pane_or_window_in_direction(direction, window, cx);
            });
        }

        fn move_item(&self, direction: SplitDirection, cx: &mut TestAppContext) {
            self.update_workspace(cx, |workspace, window, cx| {
                workspace.move_item_to_pane_or_window_in_direction(
                    &MoveItemToPaneOrWindowInDirection {
                        direction,
                        focus: true,
                        clone: false,
                    },
                    window,
                    cx,
                );
            });
        }

        fn close_active_item(&self, cx: &mut TestAppContext) {
            self.update_workspace(cx, |workspace, window, cx| {
                workspace.active_pane().update(cx, |pane, cx| {
                    pane.close_active_item(
                        &CloseActiveItem {
                            save_intent: None,
                            close_pinned: false,
                        },
                        window,
                        cx,
                    )
                    .detach();
                });
            });
        }
    }

    fn set_close_when_empty(enabled: bool, cx: &mut TestAppContext) {
        cx.update(|cx| {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings
                        .workspace
                        .detached_windows
                        .get_or_insert_default()
                        .close_when_empty = Some(enabled);
                });
            });
        });
    }

    async fn open_main_window(cx: &mut TestAppContext) -> TestWindow {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/root", json!({ "one": "" })).await;
        let project = Project::test(fs, ["root".as_ref()], cx).await;
        let handle = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        cx.run_until_parked();
        TestWindow::from_handle(handle, cx)
    }

    fn new_window_after(
        cx: &mut TestAppContext,
        open: impl FnOnce(&mut TestAppContext),
    ) -> Option<TestWindow> {
        let windows_before = cx.update(|cx| cx.windows());
        open(cx);
        let new_window = cx
            .update(|cx| cx.windows())
            .into_iter()
            .find(|window| {
                windows_before
                    .iter()
                    .all(|existing| existing.window_id() != window.window_id())
            })?
            .downcast::<MultiWorkspace>()?;
        Some(TestWindow::from_handle(new_window, cx))
    }

    fn detach_active_item(source: &TestWindow, cx: &mut TestAppContext) -> TestWindow {
        new_window_after(cx, |cx| {
            source.update_workspace(cx, |workspace, window, cx| {
                workspace.move_active_item_to_new_window(window, cx);
            });
        })
        .expect("a new window should have been opened")
    }

    #[gpui::test]
    async fn test_detached_window_holds_only_the_moved_item(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);

        let detached = detach_active_item(&main, cx);

        assert_eq!(main.labels(cx), ["a"]);
        assert_eq!(detached.labels(cx), ["b"]);
        let shares_project = cx.update(|cx| {
            main.workspace.read(cx).project() == detached.workspace.read(cx).project()
        });
        assert!(shares_project);
        detached.workspace.read_with(cx, |workspace, _| {
            assert!(workspace.is_detached_window());
            assert_eq!(workspace.database_id(), None);
        });
        assert_eq!(detached.order(cx), 1);
        assert!(detached.is_active(cx));
    }

    #[gpui::test]
    async fn test_move_item_opens_windows_on_each_side(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        main.add_item("c", false, cx);

        let right = new_window_after(cx, |cx| main.move_item(SplitDirection::Right, cx))
            .expect("moving right should open a window");
        let left = new_window_after(cx, |cx| main.move_item(SplitDirection::Left, cx))
            .expect("moving left should open a window");

        assert_eq!(main.labels(cx), ["a"]);
        assert_eq!(right.labels(cx), ["c"]);
        assert_eq!(left.labels(cx), ["b"]);
        assert!(left.order(cx) < main.order(cx));
        assert!(main.order(cx) < right.order(cx));

        left.activate(SplitDirection::Right, cx);
        assert!(main.is_active(cx));
        main.activate(SplitDirection::Right, cx);
        assert!(right.is_active(cx));
        right.activate(SplitDirection::Left, cx);
        assert!(main.is_active(cx));
        main.activate(SplitDirection::Left, cx);
        assert!(left.is_active(cx));
    }

    #[gpui::test]
    async fn test_move_item_does_not_empty_the_window(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);

        let new_window = new_window_after(cx, |cx| main.move_item(SplitDirection::Right, cx));

        assert!(new_window.is_none());
        assert_eq!(main.labels(cx), ["a"]);
    }

    #[gpui::test]
    async fn test_move_item_prefers_neighbor_pane(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        main.update_workspace(cx, |workspace, window, cx| {
            workspace.move_item_to_pane_in_direction(
                &MoveItemToPaneInDirection {
                    direction: SplitDirection::Right,
                    focus: true,
                    clone: false,
                },
                window,
                cx,
            );
        });
        main.update_workspace(cx, |workspace, window, cx| {
            workspace.activate_pane_in_direction(SplitDirection::Left, window, cx);
        });

        let new_window = new_window_after(cx, |cx| main.move_item(SplitDirection::Right, cx));

        assert!(new_window.is_none());
        assert_eq!(main.labels(cx), ["b", "a"]);
    }

    #[gpui::test]
    async fn test_move_item_crosses_into_existing_window(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);
        detached.add_item("c", true, cx);

        detached.move_item(SplitDirection::Left, cx);

        assert_eq!(main.labels(cx), ["a", "c"]);
        assert_eq!(detached.labels(cx), ["b"]);
        assert!(detached.is_open(cx));
        assert!(!cx.has_pending_prompt());
        let moved_item_is_dirty = main.workspace.read_with(cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .is_some_and(|item| item.is_dirty(cx))
        });
        assert!(moved_item_is_dirty);

        detached.move_item(SplitDirection::Left, cx);

        assert_eq!(main.labels(cx), ["a", "c", "b"]);
        assert!(!detached.is_open(cx));
    }

    #[gpui::test]
    async fn test_closing_last_item_closes_detached_window(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);

        detached.close_active_item(cx);

        assert!(!detached.is_open(cx));
        assert!(main.is_open(cx));
    }

    #[gpui::test]
    async fn test_close_when_empty_disabled_keeps_detached_window(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        set_close_when_empty(false, cx);
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);

        detached.close_active_item(cx);

        assert!(detached.is_open(cx));
        assert!(detached.labels(cx).is_empty());
    }

    #[gpui::test]
    async fn test_moving_item_within_detached_window_keeps_it_open(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);
        detached.add_item("c", false, cx);

        detached.update_workspace(cx, |workspace, window, cx| {
            workspace.move_item_to_pane_in_direction(
                &MoveItemToPaneInDirection {
                    direction: SplitDirection::Down,
                    focus: true,
                    clone: false,
                },
                window,
                cx,
            );
        });
        detached.update_workspace(cx, |workspace, window, cx| {
            workspace.activate_pane_in_direction(SplitDirection::Up, window, cx);
        });
        detached.update_workspace(cx, |workspace, window, cx| {
            workspace.move_item_to_pane_in_direction(
                &MoveItemToPaneInDirection {
                    direction: SplitDirection::Down,
                    focus: true,
                    clone: false,
                },
                window,
                cx,
            );
        });

        assert!(detached.is_open(cx));
        assert_eq!(detached.labels(cx).len(), 2);
    }

    #[gpui::test]
    async fn test_main_window_stays_open_when_emptied(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);

        main.move_item(SplitDirection::Right, cx);

        assert!(main.labels(cx).is_empty());
        assert!(main.is_open(cx));
        assert_eq!(detached.labels(cx), ["b", "a"]);
    }

    #[gpui::test]
    async fn test_transfer_to_closed_window_keeps_item(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);
        let closed_window = ProjectWindow {
            window: detached.handle,
            workspace: detached.workspace.clone(),
        };
        detached
            .handle
            .update(cx, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();

        main.update_workspace(cx, |workspace, window, cx| {
            workspace.transfer_active_item_to_window(closed_window, true, false, window, cx);
        });

        assert_eq!(main.labels(cx), ["a"]);
        assert!(main.is_open(cx));
    }

    #[gpui::test]
    async fn test_upstream_pane_actions_stay_in_window(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);
        detached.add_item("c", false, cx);

        detached.update_workspace(cx, |workspace, window, cx| {
            workspace.move_item_to_pane_in_direction(
                &MoveItemToPaneInDirection {
                    direction: SplitDirection::Left,
                    focus: true,
                    clone: false,
                },
                window,
                cx,
            );
        });
        detached.update_workspace(cx, |workspace, window, cx| {
            workspace.focus_center_pane(window, cx);
            workspace.activate_pane_in_direction(SplitDirection::Left, window, cx);
        });

        assert_eq!(main.labels(cx), ["a"]);
        assert_eq!(detached.labels(cx), ["b", "c"]);
        assert_eq!(
            detached
                .workspace
                .read_with(cx, |workspace, _| workspace.panes().len()),
            2
        );
        assert!(detached.is_active(cx));
    }

    #[gpui::test]
    async fn test_detached_window_keeps_starting_panels_closed(cx: &mut TestAppContext) {
        let main = open_main_window(cx).await;
        main.add_item("a", false, cx);
        main.add_item("b", false, cx);
        let detached = detach_active_item(&main, cx);

        for window in [&main, &detached] {
            window.update_workspace(cx, |workspace, window, cx| {
                let panel = cx.new(|cx| TestPanel {
                    starts_open: true,
                    ..TestPanel::new(DockPosition::Left, 100, cx)
                });
                workspace.add_panel(panel, window, cx);
            });
        }

        let left_dock_open = |window: &TestWindow, cx: &mut TestAppContext| {
            window
                .workspace
                .read_with(cx, |workspace, cx| workspace.left_dock().read(cx).is_open())
        };
        assert!(left_dock_open(&main, cx));
        assert!(!left_dock_open(&detached, cx));
    }
}
