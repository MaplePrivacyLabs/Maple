//! Tests for the chat screen.

mod state_tests {
    use std::sync::Arc;

    use crate::backend::ToolStartSummary;
    use crate::ui::chat::attachments::MAX_DRAFT_ATTACHMENTS;
    use crate::ui::chat::cache::{INLINE_PARSE_LIMIT, MAX_DIFF_LINES, ORDINAL_SPACING};
    use crate::ui::chat::composer::SideThreadTurn;
    use crate::ui::chat::computers::ProjectTarget;
    use crate::ui::chat::sidebar::{RenameTarget, SidebarEvent, TaskMove, root_display_name};
    use crate::ui::chat::transcript::{diff_counts, diff_lines_for, tool_label_title};
    use crate::ui::chat::*;
    use gpui::{Context, TestAppContext};
    use maple_agent::agent::{
        AgentMcpServer, AgentMcpTransport, AgentSessionIntegrationKind, AgentTaskState,
        RecentProjectRoot,
    };

    fn summary(id: &str, title: &str) -> AgentSessionSummary {
        summary_at(id, title, "/tmp/proj")
    }

    fn summary_at(id: &str, title: &str, project_root: &str) -> AgentSessionSummary {
        AgentSessionSummary {
            web_enabled: true,
            permission_mode: Default::default(),
            permission_mode_revision: None,
            state: AgentTaskState::Active,
            acp: false,
            id: id.to_string(),
            title: title.to_string(),
            project_root: project_root.to_string(),
            created_ms: 0,
            updated_ms: 0,
            message_count: 1,
            model: None,
            thinking_level: None,
        }
    }

    fn recent_root(path: &str) -> RecentProjectRoot {
        named_root(path, &root_display_name(path), 0)
    }

    fn named_root(path: &str, name: &str, name_revision: u64) -> RecentProjectRoot {
        RecentProjectRoot {
            path: path.to_string(),
            name: name.to_string(),
            last_used_ms: 0,
            is_default_workspace: false,
            name_revision,
        }
    }

    /// A project root that `select_project_root` accepts on every platform. A bare
    /// `/name` has a root but no drive, so `Path::is_absolute` rejects it on
    /// Windows and the switch never starts.
    fn absolute_fixture_root(name: &str) -> String {
        if cfg!(windows) {
            format!("C:\\{name}")
        } else {
            format!("/{name}")
        }
    }

    /// Model a connected catalog without asking its empty fixture stores to
    /// replace the supplied summary pages. Disconnected snapshots deliberately
    /// cannot expose actionable tasks in the real sidebar.
    fn set_computer_snapshots(
        chat: &mut ChatScreen,
        computers: Arc<Vec<computers::Computer>>,
        cx: &mut Context<ChatScreen>,
    ) {
        let mut computers = computers.as_ref().clone();
        for computer in &mut computers {
            if computer.backend.is_none() {
                computer.backend = Some(
                    chat.computers
                        .iter()
                        .find(|existing| existing.key == computer.key)
                        .and_then(|existing| existing.backend.clone())
                        .unwrap_or_else(|| {
                            if let Some(key) = &computer.key {
                                Arc::new(AgentBackend::for_remote_test(key).unwrap())
                            } else {
                                chat.backend.clone()
                            }
                        }),
                );
            }
        }
        chat.set_computers(Arc::new(computers), cx);
        chat.sidebar.update(cx, |sidebar, _| {
            sidebar.seed_computer_snapshot_pages_for_test();
        });
    }

    #[gpui::test]
    fn computer_catalog_buffers_summary_changes_without_loading_transcripts(
        cx: &mut TestAppContext,
    ) {
        use maple_agent::agent::{AgentRunEvent, AgentRuntimeStatus};
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.navigation_only = true;
            this.visible = false;
            this.selected_session = None;
            this.host_recovery.events = Some(Vec::new());
            for _ in 0..1000 {
                this.handle_service_event(
                    AgentServiceEvent::TimelineItem {
                        session_id: "remote-task".into(),
                        run_id: Some("run".into()),
                        item: item("reply", "message", Some("streaming text")),
                    },
                    cx,
                );
            }
            this.handle_service_event(
                AgentServiceEvent::SessionCreated(summary("remote-task", "New remote title")),
                cx,
            );
            this.handle_service_event(
                AgentServiceEvent::Run {
                    session_id: "remote-task".into(),
                    run_id: "run".into(),
                    event: AgentRunEvent::Started,
                },
                cx,
            );
            assert!(!this.host_recovery.overflow);
            assert_eq!(this.host_recovery.events.as_ref().unwrap().len(), 2);
            let events = this.host_recovery.events.take().unwrap();
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: Some("/other/machine".into()),
                        recent_roots: vec![recent_root("/other/machine")],
                        latest: None,
                        sessions: Vec::new(),
                        questions: Vec::new(),
                    },
                    status: AgentRuntimeStatus {
                        running: true,
                        project_root: None,
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
            this.handle_service_events(events, cx);
            this.finish_navigation_bootstrap(cx);
            assert!(this.navigation_only);
            assert!(this.navigation_ready);
            assert!(this.selected_session.is_none());
            assert!(this.timeline.is_empty());
            assert_eq!(this.sessions[0].title, "New remote title");
            assert_eq!(
                this.active_runs.get("remote-task").map(String::as_str),
                Some("run")
            );
            assert_eq!(this.project_root.as_deref(), Some("/other/machine"));
            this.handle_service_event(AgentServiceEvent::HostReconnecting, cx);
            let cached = this.computer_snapshot("Office".into(), cx);
            assert_eq!(cached.sessions.len(), 1);
            assert!(cached.error.is_some());
        });
    }

    #[gpui::test]
    fn completion_in_a_background_computer_stays_unread_until_opened(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Remote work")];
            this.selected_session = Some("s1".into());
            this.set_visible(false, cx);
            this.handle_run_event(
                "s1",
                "run",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );
            assert!(this.completed_unread_sessions.contains("s1"));
            // Merely receiving another summary or snapshot does not read it.
            this.sync_sidebar(cx);
            assert!(
                this.computer_snapshot("Office".into(), cx)
                    .activity
                    .unread
                    .contains("s1")
            );
            this.set_visible(true, cx);
            assert!(!this.completed_unread_sessions.contains("s1"));
        });
    }

    #[gpui::test]
    fn computer_projects_keep_identical_paths_and_task_ids_separate(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use super::super::computers::{Computer, Destination, Navigate, Project};
        use super::super::sidebar::SidebarEntry;
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx);
            });
            this.sessions = vec![summary("same-id", "Local task")];
            this.recent_roots = vec![recent_root("/tmp/proj")];
            this.sync_sidebar(cx);
            let local = this.computer_snapshot("This computer".into(), cx);
            let remote = Computer {
                key: Some("paired-device".into()),
                label: "Office Mac".into(),
                backend: None,
                host_epoch: 0,
                project_names: HashMap::new(),
                projects: vec![Project {
                    path: "/tmp/proj".into(),
                    label: "proj".into(),
                }],
                sessions: vec![summary("same-id", "Remote\r\ntask")],
                activity: TaskActivity {
                    running: HashSet::from(["same-id".into()]),
                    ..TaskActivity::default()
                },
                pinned: Vec::new(),
                loading: false,
                error: None,
            };
            set_computer_snapshots(this, Arc::new(vec![local.clone(), remote.clone()]), cx);
            this.sidebar.update(cx, |sidebar, _| {
                assert_eq!(
                    sidebar
                        .entries()
                        .iter()
                        .filter(|e| matches!(e, SidebarEntry::ComputerProject(_)))
                        .count(),
                    2
                );
                assert_eq!(
                    sidebar
                        .entries()
                        .iter()
                        .filter(|e| matches!(e, SidebarEntry::Task(_)))
                        .count(),
                    1
                );
                let entry = *sidebar
                    .entries()
                    .iter()
                    .find(|e| matches!(e, SidebarEntry::OtherTask(_)))
                    .unwrap();
                let SidebarEntry::OtherTask(index) = entry else {
                    unreachable!()
                };
                assert_eq!(sidebar.other_task_title(index), Some("Remote task"));
                assert_eq!(
                    sidebar.computer_target(entry),
                    Some(navigation::SidebarTarget::Computer(Navigate {
                        computer: Some("paired-device".into()),
                        destination: Destination::Task("same-id".into()),
                    }))
                );
            });
            this.selected_session = Some("same-id".into());
            this.sync_sidebar_selection(cx);
            assert_eq!(
                this.task_step_target(1, cx).map(|(_, request)| request),
                Some(Navigate {
                    computer: Some("paired-device".into()),
                    destination: Destination::Task("same-id".into()),
                })
            );
            // Another computer's rows show its tasks' full status.
            for (activity, shown) in [
                (
                    TaskActivity {
                        running: HashSet::from(["same-id".into()]),
                        waiting: HashSet::from(["same-id".into()]),
                        ..TaskActivity::default()
                    },
                    SessionActivity::NeedsYou,
                ),
                (
                    TaskActivity {
                        failed: HashSet::from(["same-id".into()]),
                        ..TaskActivity::default()
                    },
                    SessionActivity::Failed,
                ),
            ] {
                let remote = Computer {
                    activity,
                    ..remote.clone()
                };
                set_computer_snapshots(this, Arc::new(vec![local.clone(), remote]), cx);
                let sidebar = this.sidebar.read(cx);
                let Some(SidebarEntry::OtherTask(index)) = sidebar
                    .entries()
                    .iter()
                    .find(|e| matches!(e, SidebarEntry::OtherTask(_)))
                    .copied()
                else {
                    panic!("the remote task has a row");
                };
                assert_eq!(sidebar.other_task_activity(index), Some(shown));
            }
            // The projection never merges foreign records into the local runtime list.
            assert_eq!(this.sessions.len(), 1);
            assert_eq!(this.sessions[0].title, "Local task");
            this.sessions
                .push(summary_at("other", "Other project", "/other"));
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx);
                sidebar.set_project_filter(Some("/tmp/proj".into()), cx);
                assert_eq!(sidebar.grouped_project_names(), ["proj"]);
                assert!(!sidebar.entries().iter().any(|entry| matches!(
                    entry,
                    SidebarEntry::OtherTask(_) | SidebarEntry::ComputerProject(_)
                )));
            });
            let local = this.computer_snapshot("This computer".into(), cx);
            set_computer_snapshots(this, Arc::new(vec![local]), cx);
            assert_eq!(this.sidebar.read(cx).project_filter(), None);
            assert_eq!(
                this.sidebar.read(cx).grouped_project_names(),
                ["proj", "other"]
            );
            assert!(!this.sidebar.read(cx).entries().iter().any(|e| matches!(
                e,
                SidebarEntry::OtherTask(_) | SidebarEntry::ComputerProject(_)
            )));
        });
    }

    #[gpui::test]
    fn computer_project_search_and_live_summary_refresh(cx: &mut TestAppContext) {
        use super::super::computers::{Computer, Project};
        use super::super::sidebar::SidebarEntry;
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.sessions = vec![summary("local", "Local title")];
            this.sync_sidebar(cx);
            let local = this.computer_snapshot("This computer".into(), cx);
            let mut remote = Computer::pending("peer".into(), "Office Mac".into(), None);
            remote.projects = vec![Project {
                path: "/remote".into(),
                label: "Remote folder".into(),
            }];
            remote.sessions = vec![summary_at("remote", "Before title", "/remote")];
            set_computer_snapshots(this, Arc::new(vec![local.clone(), remote.clone()]), cx);
            this.set_sidebar_filter("after title", cx);
            assert!(
                !this
                    .sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|e| matches!(e, SidebarEntry::OtherTask(_)))
            );
            remote.sessions[0].title = "After title".into();
            set_computer_snapshots(this, Arc::new(vec![local, remote]), cx);
            assert!(
                this.sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|e| matches!(e, SidebarEntry::OtherTask(_)))
            );
            this.set_sidebar_filter("office mac", cx);
            assert!(
                this.sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|e| matches!(e, SidebarEntry::OtherTask(_)))
            );
            assert!(
                !this
                    .sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|e| matches!(e, SidebarEntry::Task(_)))
            );
        });
    }

    #[gpui::test]
    fn project_name_events_refresh_visible_and_background_catalogs(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.project_root = Some("/tmp/proj".into());
            this.sessions = vec![summary("s1", "Unchanged task")];
            this.replace_timeline(vec![user_item("message", "Unchanged transcript")]);
            for (background, before, after, revision) in [
                (false, "Original label", "Visible owner label", 1),
                (true, "Visible owner label", "Background owner label", 2),
            ] {
                this.navigation_only = background;
                this.visible = !background;
                this.apply_recent_roots(vec![named_root("/tmp/proj", before, revision - 1)], cx);
                let selected = this.selected_session.clone();
                let generation = this.selection_generation;
                assert!(this.apply_service_event(
                    AgentServiceEvent::ProjectsChanged {
                        user_id: "user".into(),
                        roots: vec![named_root("/tmp/proj", after, revision)],
                    },
                    cx,
                ));
                assert_eq!(this.project_label(cx), after);
                assert_eq!(this.project_label.as_ref(), after);
                assert_eq!(this.sidebar.read(cx).rows()[0].project_name.as_ref(), after);
                let catalog = this.computer_snapshot("Owner computer".into(), cx);
                assert_eq!(catalog.projects[0].path, "/tmp/proj");
                assert_eq!(catalog.projects[0].label.as_ref(), after);
                this.set_sidebar_filter(before, cx);
                assert!(
                    this.sidebar_active(cx).is_empty(),
                    "old label no longer matches"
                );
                this.set_sidebar_filter(&after.to_uppercase(), cx);
                assert_eq!(this.sidebar_active(cx), vec![0], "new label is searchable");
                this.set_sidebar_filter("", cx);
                assert_eq!(this.selected_session, selected);
                assert_eq!(this.selection_generation, generation);
                assert_eq!(this.timeline[0].id, "message");
                assert_eq!(this.sessions[0].title, "Unchanged task");
                assert!(!this.apply_service_event(
                    AgentServiceEvent::ProjectsChanged {
                        user_id: "another-account".into(),
                        roots: vec![named_root("/tmp/proj", "Wrong account", 999)],
                    },
                    cx,
                ));
                assert_eq!(this.project_label(cx), after);
                assert_eq!(this.recent_roots[0].name_revision, revision);
            }
        });
    }

    #[gpui::test]
    fn project_name_delta_preserves_other_loaded_projects(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.apply_recent_roots(
                vec![
                    named_root("/tmp/proj", "Original name", 1),
                    named_root("/another/project", "Other project", 3),
                ],
                cx,
            );
            let selection = this.selected_session.clone();
            let generation = this.selection_generation;
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![named_root("/tmp/proj", "Owner rename", 2)],
                },
                cx,
            ));
            assert_eq!(this.recent_roots.len(), 2);
            assert_eq!(this.recent_roots[0].name, "Owner rename");
            assert_eq!(this.recent_roots[1].name, "Other project");
            assert_eq!(
                this.sidebar.read(cx).navigation_roots(),
                vec!["/tmp/proj", "/another/project"]
            );
            assert_eq!(this.selected_session, selection);
            assert_eq!(this.selection_generation, generation);
        });
    }

    #[gpui::test]
    fn removed_workspace_anchor_stays_hidden_until_an_owner_restore(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let mut workspace = named_root("/workspace", "Maple Workspace", 7);
            workspace.is_default_workspace = true;
            let other = named_root("/another/project", "Other project", 2);
            this.apply_recent_roots(vec![workspace.clone(), other.clone()], cx);
            // A first page can omit an older, still-listed workspace. That
            // ordinary absence must retain its separately loaded anchor.
            let page = || maple_agent::store::NavigationProjectPage {
                projects: vec![maple_agent::store::ProjectSummary {
                    root: other.path.clone(),
                    display_name: Some(other.name.clone()),
                    name_revision: other.name_revision,
                    is_default_workspace: false,
                    last_used_ms: 0,
                    position: None,
                    truncated: false,
                }],
                next_cursor: Some("more-projects".into()),
            };
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.apply_project_page_for_test(page(), cx);
                assert!(sidebar.navigation_roots().contains(&workspace.path));
            });
            assert!(!this.apply_service_event(
                AgentServiceEvent::ProjectRemoved {
                    user_id: "different-account".into(),
                    project_root: workspace.path.clone(),
                },
                cx,
            ));
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectRemoved {
                    user_id: "user".into(),
                    project_root: workspace.path.clone(),
                },
                cx,
            ));
            // A pushed removal (including one from another controller),
            // later page refreshes, and stale metadata all keep it hidden.
            this.sidebar.update(cx, |sidebar, cx| {
                assert!(sidebar.project_is_removed(&workspace.path));
                sidebar.apply_project_page_for_test(page(), cx);
                sidebar.merge_project_metadata(vec![workspace.clone()], cx);
                assert!(!sidebar.navigation_roots().contains(&workspace.path));
            });
            assert!(
                !this
                    .recent_roots
                    .iter()
                    .any(|root| root.path == workspace.path)
            );

            // Only an owner-issued selection/restore or an authoritative
            // project page lists the path again.
            this.restore_selected_project(workspace.clone(), cx);
            this.sidebar.update(cx, |sidebar, cx| {
                assert!(!sidebar.project_is_removed(&workspace.path));
                sidebar.apply_project_page_for_test(page(), cx);
                assert!(sidebar.navigation_roots().contains(&workspace.path));
            });
            assert!(
                this.recent_roots
                    .iter()
                    .any(|root| root.path == workspace.path)
            );

            // If removal happened while disconnected, no push is available.
            // Recovery's separate default-project lookup reports None, so its
            // bootstrap roots omit the anchor even if it is still cached.
            this.selected_session = None;
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: Some(other.path.clone()),
                        recent_roots: vec![other.clone()],
                        sessions: Vec::new(),
                        latest: None,
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: false,
                        project_root: Some(other.path.clone()),
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.apply_project_page_for_test(page(), cx);
                assert!(sidebar.project_is_removed(&workspace.path));
                assert!(!sidebar.navigation_roots().contains(&workspace.path));
            });
        });
    }

    #[gpui::test]
    fn project_name_revisions_survive_stale_events_snapshots_and_explicit_reset(
        cx: &mut TestAppContext,
    ) {
        use maple_agent::agent::AgentRuntimeStatus;
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.navigation_only = true;
            this.visible = false;
            this.selected_session = None;
            this.project_root = Some("/tmp/proj".into());
            this.sessions = vec![summary("s1", "Existing task")];
            this.apply_recent_roots(vec![named_root("/tmp/proj", "Latest owner name", 8)], cx);
            for old_name in ["Older alias", "proj"] {
                assert!(!this.apply_service_event(
                    AgentServiceEvent::ProjectsChanged {
                        user_id: "user".into(),
                        roots: vec![named_root("/tmp/proj", old_name, 7)],
                    },
                    cx,
                ));
                assert_eq!(this.project_label(cx), "Latest owner name");
            }
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: Some("/tmp/proj".into()),
                        recent_roots: vec![named_root("/tmp/proj", "Stale snapshot", 6)],
                        latest: None,
                        sessions: vec![summary("s1", "Existing task")],
                        questions: Vec::new(),
                    },
                    status: AgentRuntimeStatus {
                        running: true,
                        project_root: Some("/tmp/proj".into()),
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
            assert_eq!(this.project_label(cx), "Latest owner name");
            assert_eq!(this.recent_roots[0].name_revision, 8);
            // Resetting to the folder name is a newer owner action, not an
            // absent label that an old rename or pre-reset snapshot can restore.
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![named_root("/tmp/proj", "proj", 9)],
                },
                cx,
            ));
            this.apply_recent_roots(vec![named_root("/tmp/proj", "Latest owner name", 8)], cx);
            assert_eq!(this.project_label(cx), "proj");
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "proj"
            );
            assert_eq!(this.recent_roots[0].name_revision, 9);
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![named_root("/tmp/proj", "Newer rename", 10)],
                },
                cx,
            ));
            assert_eq!(this.project_label(cx), "Newer rename");
            // A list requested before this project was registered/restored may
            // omit it altogether. That is not permission to forget its newer
            // name revision while an existing task/header still references it.
            this.apply_recent_roots(vec![recent_root("/another/project")], cx);
            assert!(
                this.recent_roots
                    .iter()
                    .all(|root| root.path != "/tmp/proj")
            );
            assert_eq!(this.project_label(cx), "Newer rename");
            assert_eq!(this.project_label.as_ref(), "Newer rename");
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "Newer rename"
            );
            // An even older snapshot can then reintroduce the path. Preserve
            // the owner-issued high-water revision independently of membership.
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: Some("/tmp/proj".into()),
                        recent_roots: vec![named_root("/tmp/proj", "Before restoration", 8)],
                        latest: None,
                        sessions: vec![summary("s1", "Existing task")],
                        questions: Vec::new(),
                    },
                    status: AgentRuntimeStatus {
                        running: true,
                        project_root: Some("/tmp/proj".into()),
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
            assert_eq!(this.project_label(cx), "Newer rename");
            assert_eq!(this.project_label.as_ref(), "Newer rename");
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "Newer rename"
            );
            assert_eq!(this.recent_roots[0].name, "Newer rename");
            assert_eq!(this.recent_roots[0].name_revision, 10);
        });
    }

    #[gpui::test]
    fn unloaded_project_owner_label_survives_task_search_projection(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let root = "/tmp/ordinary-folder";
            let task = maple_agent::store::TaskSummary {
                uuid: "label-match".into(),
                title: "Discuss next step".into(),
                project_root: root.into(),
                project_display_name: Some("Nebula Planning".into()),
                state: "active".into(),
                kind: "desktop".into(),
                pinned_ms: None,
                web_enabled: false,
                permission_mode: None,
                permission_mode_revision: None,
                model: None,
                thinking_level: None,
                message_count: 1,
                created_ms: 0,
                updated_ms: 1,
                truncated: false,
            };
            assert!(!task.title.to_lowercase().contains("nebula"));
            assert!(!root.contains("nebula"));
            assert_eq!(this.sidebar.read(cx).root_name(root), "ordinary-folder");
            for project in [None, Some(root.to_owned())] {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.apply_search_page_for_test("nebula", project, vec![task.clone()], cx);
                    assert_eq!(sidebar.active_rows().len(), 1);
                    let row = &sidebar.rows()[sidebar.active_rows()[0]];
                    assert_eq!(row.title.as_ref(), "Discuss next step");
                    assert_eq!(row.project_name.as_ref(), "Nebula Planning");
                    assert!(
                        sidebar
                            .entries()
                            .iter()
                            .any(|entry| matches!(entry, sidebar::SidebarEntry::Task(_)))
                    );
                });
            }
            // A newer pushed owner name still supersedes unversioned labels
            // carried by task pages, including a delayed old search reply.
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![named_root(root, "Renamed owner project", 2)],
                },
                cx
            ));
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.apply_search_page_for_test("nebula", None, vec![task], cx);
                assert!(sidebar.active_rows().is_empty());
                assert_eq!(sidebar.root_name(root), "Renamed owner project");
            });
        });
    }

    #[gpui::test]
    fn recovery_reauthorizes_an_unloaded_project_label_before_search(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let root = "/tmp/older-project";
            let owner_page = (0..50)
                .map(|index| named_root(&format!("/tmp/recent-{index:02}"), "Recent project", 1))
                .collect::<Vec<_>>();
            let mut before_disconnect = owner_page.clone();
            before_disconnect.push(named_root(root, "Old cached label", 4));
            this.apply_recent_roots(before_disconnect, cx);
            assert_eq!(this.sidebar.read(cx).root_name(root), "Old cached label");
            assert!(!owner_page.iter().any(|project| project.path == root));

            // The successful reconnect snapshot covers fifty other projects.
            // Its callback resets unobserved labels before replaying pushes.
            this.prepare_project_cache_for_recovery(&owner_page, cx);
            this.selected_session = None;
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: None,
                        recent_roots: owner_page,
                        sessions: Vec::new(),
                        latest: None,
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: false,
                        project_root: None,
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
            let task = maple_agent::store::TaskSummary {
                uuid: "offline-label-match".into(),
                title: "Unrelated title".into(),
                project_root: root.into(),
                project_display_name: Some("ÄPFEL research".into()),
                state: "active".into(),
                kind: "desktop".into(),
                pinned_ms: None,
                web_enabled: false,
                permission_mode: None,
                permission_mode_revision: None,
                model: None,
                thinking_level: None,
                message_count: 1,
                created_ms: 0,
                updated_ms: 1,
                truncated: false,
            };
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.apply_search_page_for_test("äpfel", None, vec![task.clone()], cx);
                assert_eq!(sidebar.active_rows().len(), 1);
                let row = &sidebar.rows()[sidebar.active_rows()[0]];
                assert_eq!(row.project_name.as_ref(), "ÄPFEL research");
                assert!(
                    sidebar
                        .entries()
                        .iter()
                        .any(|entry| matches!(entry, sidebar::SidebarEntry::Task(_)))
                );
            });

            // A newer push buffered during the owner read is applied after
            // that reset; an older task-page reply still cannot undo it.
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![named_root(root, "Newest owner label", 6)],
                },
                cx
            ));
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.apply_search_page_for_test("äpfel", None, vec![task], cx);
                assert!(sidebar.active_rows().is_empty());
                assert_eq!(sidebar.root_name(root), "Newest owner label");
            });
        });
    }

    #[gpui::test]
    fn renamed_computer_project_keeps_picker_identity_and_updates_cross_computer_search(
        cx: &mut TestAppContext,
    ) {
        use super::super::computers::{Computer, Navigate};
        use super::super::sidebar::SidebarEntry;
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some("/tmp/proj".into());
            this.sessions = vec![summary("s1", "Local task")];
            this.apply_recent_roots(vec![named_root("/tmp/proj", "Local name", 1)], cx);
            let local = this.computer_snapshot("This computer".into(), cx);
            let mut remote = Computer::pending("peer".into(), "Office Mac".into(), None);
            remote.loading = false;
            remote.projects = vec![computers::Project {
                path: "/tmp/proj".into(),
                label: "Old remote label".into(),
            }];
            remote.sessions = vec![summary("s1", "Remote task")];
            set_computer_snapshots(this, Arc::new(vec![local, remote]), cx);
        });
        let requests = Rc::new(RefCell::new(Vec::new()));
        let seen = requests.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&chat, move |_, request: &Navigate, _| {
                seen.borrow_mut().push(request.clone());
            })
        });
        chat.update(cx, |this, cx| {
            let mut catalog = this.computers.as_ref().clone();
            catalog[1].projects[0].label = "Renamed remote project".into();
            this.picker_projects_fixture = Some(vec![(
                Some("peer".into()),
                named_root("/tmp/proj", "Renamed remote project", 2),
            )]);
            set_computer_snapshots(this, Arc::new(catalog), cx);
            assert_eq!(
                this.project_label(cx),
                "Local name",
                "same path on another computer is separate"
            );
            assert_eq!(
                this.computers[1].projects[0].label.as_ref(),
                "Renamed remote project"
            );
            this.set_sidebar_filter("old remote label", cx);
            assert!(
                !this
                    .sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, SidebarEntry::OtherTask(_)))
            );
            this.set_sidebar_filter("renamed remote project", cx);
            assert!(
                this.sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, SidebarEntry::OtherTask(_)))
            );
            assert!(
                !this
                    .sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .any(|entry| matches!(entry, SidebarEntry::Task(_)))
            );
            this.set_sidebar_filter("", cx);
            // The folder picker is a new task's: a saved task's folder is in
            // the sidebar.
            this.selected_session = None;
            cx.notify();
        });
        press(cx, "root-picker");
        press(cx, "computer-1-project-0");
        assert_eq!(
            requests.borrow().last(),
            Some(&Navigate {
                computer: Some("peer".into()),
                destination: Destination::RecentProject("/tmp/proj".into()),
            })
        );
    }

    #[gpui::test]
    fn navigation_before_bootstrap_keeps_only_the_latest_request(cx: &mut TestAppContext) {
        use super::super::computers::Destination;
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.navigate(Destination::Project("/obsolete".into()), cx);
            this.navigate(Destination::Overview, cx);
            assert_eq!(
                this.pending_navigation,
                Some((this.selection_generation, Destination::Overview))
            );
            this.finish_navigation_bootstrap(cx);
            assert!(this.pending_navigation.is_none());
            assert!(!this.root_selecting);
            assert_eq!(this.sidebar.read(cx).project_filter(), None);
        });
    }

    #[gpui::test]
    fn new_draft_supersedes_a_navigation_waiting_for_the_catalog(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.navigate(Destination::Task("earlier-click".into()), cx);
            this.new_session(cx);
            this.finish_navigation_bootstrap(cx);
            assert!(this.pending_navigation.is_none());
            assert!(this.selected_session.is_none());
            assert!(this.loading_session.is_none());
            assert!(this.draft);
        });
    }

    #[gpui::test]
    fn persisted_rows_with_repeated_legacy_keys_keep_distinct_view_identities(
        cx: &mut TestAppContext,
    ) {
        let chat = screen(cx);
        chat.update(cx, |this, _cx| {
            for row_seq in 1..=2 {
                let mut row = item("u7", "message", Some("same timestamp"));
                row.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                    task_id: "s1".into(),
                    rows_epoch: 0,
                    row_seq,
                    update_seq: row_seq,
                });
                this.apply_timeline_item("s1", row);
            }
            assert_eq!(this.timeline.len(), 2);
            assert_ne!(this.timeline[0].id, this.timeline[1].id);
            let mut live = item("u7", "message", Some("streamed"));
            live.live = Some(maple_agent::agent::AgentLiveRowIdentity {
                run_id: "run".into(),
                occurrence: 1,
            });
            this.apply_timeline_item("s1", live.clone());
            live.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                task_id: "s1".into(),
                rows_epoch: 0,
                row_seq: 3,
                update_seq: 3,
            });
            this.apply_timeline_item("s1", live);
            assert_eq!(this.timeline.len(), 3);
            assert_eq!(this.timeline[2].persisted.as_ref().unwrap().row_seq, 3);
        });
    }

    #[gpui::test]
    fn transcript_window_eviction_and_prepend_restore_the_visible_occurrence(
        cx: &mut TestAppContext,
    ) {
        let chat = screen(cx);
        chat.update(cx, |this, _cx| {
            let rows = (1..=2100)
                .map(|row_seq| {
                    let mut row = item("u7", "message", Some("history"));
                    row.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                        task_id: "s1".into(),
                        rows_epoch: 0,
                        row_seq,
                        update_seq: row_seq,
                    });
                    row
                })
                .collect();
            this.replace_timeline(rows);
            assert_eq!(this.timeline.len(), 2000);
            assert!(this.pages.before);
            this.list_state.scroll_to(gpui::ListOffset {
                item_ix: 10,
                offset_in_item: px(23.),
            });
            let anchor = this.scroll_anchor();
            let id = anchor.as_ref().unwrap().0.clone();
            let mut older = item("older", "message", Some("earlier"));
            older.id = "stored:s1:0:100".into();
            this.timeline.insert(0, older);
            this.bound_transcript_window(false);
            this.rebuild_window(anchor);
            let offset = this.list_state.logical_scroll_top();
            assert_eq!(this.timeline[offset.item_ix].id, id);
            assert_eq!(offset.offset_in_item, px(23.));
            assert!(this.pages.after);
            assert_eq!(this.timeline.len(), 2000);
        });
    }

    #[gpui::test]
    fn stale_commit_does_not_rekey_a_newer_live_occurrence(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, _cx| {
            let mut live = item("legacy", "message", Some("newer live output"));
            live.revision = 20;
            live.live = Some(maple_agent::agent::AgentLiveRowIdentity {
                run_id: "run".into(),
                occurrence: 1,
            });
            this.apply_timeline_item("s1", live.clone());
            let key = this.timeline[0].id.clone();
            let mut old = live;
            old.revision = 19;
            old.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                task_id: "s1".into(),
                rows_epoch: 0,
                row_seq: 1,
                update_seq: 1,
            });
            assert!(this.apply_timeline_item("s1", old).into_index().is_none());
            assert_eq!(this.timeline[0].id, key);
            assert!(this.timeline[0].persisted.is_none());
            assert_eq!(this.timeline_index.get(&key).map(|entry| entry.0), Some(0));
        });
    }

    #[gpui::test]
    fn missed_live_occurrence_survives_the_committed_tail_and_reloads(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("older history"))]);
            this.pages.after = true;
            let mut live = item("waiting-tool", "tool", Some("waiting for an answer"));
            live.revision = 100;
            live.live = Some(maple_agent::agent::AgentLiveRowIdentity {
                run_id: "run".into(),
                occurrence: 42,
            });
            live.input = Some(serde_json::json!({
                "todos": [{"content": "Deferred plan", "status": "in_progress"}]
            }));
            this.apply_incoming_item("s1", live, cx);
            assert_eq!(this.timeline.len(), 1);
            assert!(this.pages.has_missed_live());
            assert_eq!(this.timeline_revisions.get("s1"), Some(&1));
            assert_eq!(this.plan.len(), 1, "a deferred row still updates its plan");
            // Forward paging reaching durable rows cannot by itself prove
            // that a paused, uncommitted occurrence was recovered.
            this.pages.after = false;
            assert!(this.pages.has_missed_live());
            let reload = this.reload_generation;
            this.reload_paged_latest(cx);
            assert!(this.reload_generation > reload);
            let in_flight = this.reload_generation;
            this.reload_paged_latest(cx);
            assert_eq!(this.reload_generation, in_flight, "reloads coalesce");
            assert!(
                this.pages.has_missed_live(),
                "starting an open does not claim the occurrence was recovered"
            );
        });
    }

    #[gpui::test]
    fn run_finish_preserves_a_reader_above_the_tail(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("older history"))]);
            this.pages.snapshot_partial = true;
            this.list_state.pause_following_tail();
            this.active_runs.insert("s1".into(), "run-1".to_string());
            let reload = this.reload_generation;
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert_eq!(this.reload_generation, reload);
        });
    }

    #[gpui::test]
    fn run_finish_recovers_a_live_gap_at_the_tail(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("older history"))]);
            this.pages.snapshot_partial = true;
            this.active_runs.insert("s1".into(), "run-1".to_string());
            assert!(this.list_state.is_following_tail());
            let reload = this.reload_generation;
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert!(this.reload_generation > reload);
        });
    }

    #[gpui::test]
    fn task_selection_releases_a_superseded_reload(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "First"), summary("s2", "Second")];
            for task in ["s2", "s1"] {
                this.reload_paged_latest(cx);
                assert!(this.reload_pending);
                this.select_session(task, cx);
                assert!(
                    !this.reload_pending,
                    "selection must release the superseded request immediately"
                );
                let before = this.reload_generation;
                this.reload_paged_latest(cx);
                assert!(this.reload_generation > before);
                assert!(this.reload_pending);

                // A following selection is also protected when this request
                // fails rather than returning a snapshot.
                this.select_session(task, cx);
                assert!(!this.reload_pending);
            }
        });
        cx.run_until_parked();
        chat.read_with(cx, |this, _cx| {
            assert!(
                !this.reload_pending,
                "stale and failed replies cannot restore pending state"
            );
        });
    }

    #[gpui::test]
    fn automatic_completion_preserves_a_reader_who_paused_in_flight(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![
                item("older", "message", Some("Keep reading this")),
                item("newer", "message", Some("Later text")),
            ]);
            this.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(7.),
            });
            this.list_state.pause_following_tail();
            this.pages.snapshot_partial = true;
            this.pages.note_missed_live(100);
            this.reload_pending = true;
            let anchor = this.list_state.logical_scroll_top();

            assert!(!this.finish_reload_view_transition("s1", LoadMode::Recover, cx));
            assert!(!this.reload_pending);
            assert_eq!(this.list_state.logical_scroll_top(), anchor);
            assert_eq!(this.timeline[0].text.as_deref(), Some("Keep reading this"));
            assert!(this.pages.has_live_gap(), "recovery remains available");

            // Deferring the automatic open must not disable explicit Jump.
            let before = this.reload_generation;
            this.reload_paged_latest(cx);
            assert!(this.reload_generation > before);
        });
    }

    #[gpui::test]
    fn forward_tail_rebuild_preserves_its_own_recovery(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("Older history"))]);
            this.timeline.extend([
                item("forward-1", "message", Some("Forward row")),
                item("forward-2", "message", Some("Committed tail")),
            ]);
            this.pages.note_missed_live(100);
            this.list_state.set_follow_mode(gpui::FollowMode::Tail);
            let following_tail = this.list_state.is_following_tail();

            assert!(following_tail);
            let anchor = this.history_page_anchor(true);
            this.rebuild_window(anchor);
            assert!(
                this.list_state.is_following_tail(),
                "the page rebuild must not look like reader scrolling"
            );
            this.reload_pending = true;
            assert!(this.finish_reload_view_transition("s1", LoadMode::Recover, cx));
            assert!(!this.reload_pending);
        });
    }

    #[gpui::test]
    fn automatic_completion_also_defers_inside_history(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("Older history"))]);
            this.pages.after = true;
            this.pages.snapshot_partial = true;
            this.reload_pending = true;
            assert!(this.list_state.is_following_tail());

            assert!(!this.finish_reload_view_transition("s1", LoadMode::Recover, cx));
            assert!(!this.reload_pending);
            assert_eq!(this.timeline[0].id, "history");
            assert!(this.pages.has_live_gap());
        });
    }

    #[gpui::test]
    fn run_finish_preserves_the_bottom_of_a_historical_window(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.replace_timeline(vec![item("history", "message", Some("Older history"))]);
            this.pages.after = true;
            this.pages.note_missed_live(100);
            assert!(this.list_state.is_following_tail());
            this.active_runs.insert("s1".into(), "run-1".to_string());
            let reload = this.reload_generation;
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert_eq!(this.reload_generation, reload);
            assert!(this.pages.has_missed_live());
        });
    }

    fn item(id: &str, item_type: &str, text: Option<&str>) -> AgentTimelineItem {
        AgentTimelineItem {
            call_id: None,
            label: None,
            persisted: None,
            live: None,
            truncated: None,
            revision: 0,
            id: id.to_string(),
            item_type: item_type.to_string(),
            role: None,
            title: None,
            text: text.map(str::to_string),
            status: None,
            input: None,
            output: None,
            created_ms: 0,
            merge: "replace".to_string(),
        }
    }

    fn user_item(id: &str, text: &str) -> AgentTimelineItem {
        AgentTimelineItem {
            role: Some("user".to_string()),
            ..item(id, "message", Some(text))
        }
    }

    /// The host's semantic label, not a characteristic shape in the input,
    /// authorizes file-change accounting.
    fn file_tool(tool: &str, input: serde_json::Value) -> AgentTimelineItem {
        AgentTimelineItem {
            status: Some("completed".to_string()),
            label: Some(maple_agent::agent::AgentTimelineLabel {
                kind: "tool".to_string(),
                name: Some(tool.to_string()),
                detail: None,
            }),
            input: Some(input),
            ..item(tool, "tool", None)
        }
    }

    /// Serializes constructions that read the shared settings snapshot while
    /// another fixture installs its own host-backed settings cache.
    use crate::settings::SETTINGS_IO_LOCK as SETTINGS_LOCK;

    #[gpui::test]
    fn locale_switch_preserves_draft_task_filter_and_semantic_notice(cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        crate::ui::i18n::apply_preference(Some("en"));
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.sessions = vec![summary("chosen", "User title: Configuración")];
            chat.selected_session = Some("chosen".into());
            chat.sync_sidebar(cx);
            chat.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_project_filter(Some("/user/project".into()), cx);
            });
            let composer = cx.new(|cx| TextInput::new("", cx));
            composer.update(cx, |input, cx| input.set_text("/comp", cx));
            chat.composer = Some(composer);
            chat.notice = Some(UiText::key("chat-compacted"));
            let generation = chat.selection_generation;
            for (locale, notice, description) in [
                ("es", "Conversación compactada", "Resume la conversación"),
                ("en", "Conversation compacted", "Summarize the conversation"),
            ] {
                crate::ui::i18n::apply_preference(Some(locale));
                chat.refresh_locale(cx);
                assert_eq!(chat.notice.as_ref().unwrap().resolve().as_ref(), notice);
                assert_eq!(chat.composer.as_ref().unwrap().read(cx).text_ref(), "/comp");
                assert_eq!(chat.selected_session.as_deref(), Some("chosen"));
                assert_eq!(chat.selection_generation, generation);
                assert_eq!(chat.sessions[0].title, "User title: Configuración");
                assert_eq!(
                    chat.sidebar.read(cx).project_filter(),
                    Some("/user/project")
                );
                assert_eq!(chat.slash_entries[0].name, "compact");
                assert!(chat.slash_entries[0].description.starts_with(description));
            }
            chat.replace_timeline(
                (0..20)
                    .map(|index| item(&format!("row-{index}"), "message", Some("User content")))
                    .collect(),
            );
            chat.list_state.scroll_to(gpui::ListOffset {
                item_ix: 7,
                offset_in_item: px(13.),
            });
            let anchor = chat.list_state.logical_scroll_top();
            for locale in ["es", "en"] {
                crate::ui::i18n::apply_preference(Some(locale));
                chat.refresh_locale(cx);
                let after = chat.list_state.logical_scroll_top();
                assert_eq!(after.item_ix, anchor.item_ix);
                assert_eq!(after.offset_in_item, anchor.offset_in_item);
                assert_eq!(chat.timeline[7].text.as_deref(), Some("User content"));
                assert_eq!(chat.composer.as_ref().unwrap().read(cx).text_ref(), "/comp");
            }
        });
    }

    fn screen(cx: &mut TestAppContext) -> Entity<ChatScreen> {
        let _guard = SETTINGS_LOCK.lock();
        let backend = std::sync::Arc::new(
            crate::backend::AgentBackend::for_test("http://127.0.0.1:9".to_string(), String::new())
                .expect("backend"),
        );
        // This gpui's test scheduler flags activity on other threads unless
        // parking is allowed; the backend runtime and attachment worker run on tokio.
        cx.executor().allow_parking();
        let screen = cx.new(|cx| {
            let mut screen = ChatScreen::new_inner_for_test(backend, "user".to_string(), cx);
            screen.selected_session = Some("s1".to_string());
            screen
        });
        // Sections must not depend on presentation preferences left in the
        // shared settings cache by an earlier fixture.
        screen.update(cx, |this, cx| {
            this.sidebar
                .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
            this.permission_mode = Default::default();
            this.new_task_permission_mode = Default::default();
        });
        screen
    }

    /// A chat screen in an active window, with the shipped key bindings.
    /// `setup` runs on the screen before the first frame.
    fn chat_window(
        cx: &mut TestAppContext,
        setup: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
    ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
        let backend = {
            let _guard = SETTINGS_LOCK.lock();
            std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            )
        };
        chat_window_in(cx, backend, setup)
    }

    /// `chat_window` on a backend the test built, for tests that read
    /// something back through it.
    fn chat_window_in(
        cx: &mut TestAppContext,
        backend: Arc<crate::backend::AgentBackend>,
        setup: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
    ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // A column, so the screen fills the window and the sidebar
                // list has room for its rows. It follows the window, so a
                // test can narrow it.
                div().size_full().flex().flex_col().child(self.chat.clone())
            }
        }
        cx.executor().allow_parking();
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.trust_prompts = false;
            chat.sidebar
                .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
            setup(&mut chat, cx);
            chat
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        // Focus events carry no path while the window is inactive.
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (chat, cx)
    }

    /// The sidebar asks for its saved order as it is built, and the fixture's
    /// backend refuses on a real thread. A late refusal raised a notice that
    /// moved the layout under tests that had already measured it.
    #[gpui::test]
    fn fixture_leaves_no_saved_order_request_to_raise_a_late_notice(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        // The refusal takes about a millisecond; give a late one ample time.
        std::thread::sleep(std::time::Duration::from_millis(50));
        cx.run_until_parked();
        let notice = chat.read_with(cx, |this, _| this.notice.clone());
        assert!(notice.is_none(), "unexpected notice: {notice:?}");
    }

    fn todo_item(id: &str, todos: serde_json::Value) -> AgentTimelineItem {
        AgentTimelineItem {
            status: Some("completed".to_string()),
            input: Some(serde_json::json!({ "todos": todos })),
            ..item(id, "tool", None)
        }
    }

    #[gpui::test]
    fn transcript_context_menu_copies_link_destinations(cx: &mut TestAppContext) {
        let url = "https://example.test/docs?q=maple#install";
        let (chat, cx) = chat_window(cx, |this, _| {
            let mut reply = item(
                "reply",
                "message",
                Some(&format!("[Read the docs]({url}) and ordinary text")),
            );
            reply.role = Some("assistant".into());
            this.replace_timeline(vec![reply]);
        });
        let row = cx.debug_bounds("timeline-row-reply").expect("reply");
        let at = gpui::point(row.left() + px(5.), row.top() + px(10.));
        let right_click = |cx: &mut gpui::VisualTestContext, at| {
            cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
            cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
            cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
            cx.run_until_parked();
        };
        right_click(cx, at);
        assert!(cx.debug_bounds("transcript-menu-copy-link").is_some());
        assert!(!cx.update(|_, app| {
            chat.read(app)
                .selection
                .as_ref()
                .unwrap()
                .read(app)
                .has_selection()
        }));
        press(cx, "transcript-menu-copy-link");
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
            Some(url.to_owned()),
        );
        assert!(chat.update(cx, |this, _| this.popup.open_key().is_none()));

        // A later press past the text must not reuse the previous link.
        right_click(cx, gpui::point(row.right() - px(20.), at.y));
        assert!(cx.debug_bounds("transcript-menu").is_some());
        assert!(cx.debug_bounds("transcript-menu-copy-link").is_none());
        cx.simulate_keystrokes("escape");

        // Link actions coexist with copying an existing text selection.
        chat.update(cx, |this, cx| this.select_all_text(cx));
        cx.run_until_parked();
        right_click(cx, at);
        assert!(cx.debug_bounds("transcript-menu-copy-link").is_some());
        press(cx, "transcript-menu-copy");
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
            Some("Read the docs and ordinary text".to_owned()),
        );

        // Bare URLs and table cells use the same hit testing and clipboard path.
        for (source, table) in [
            (url.to_owned(), false),
            (
                format!("| Docs |\n| --- |\n| [Read the docs]({url}) |"),
                true,
            ),
        ] {
            chat.update(cx, |this, cx| {
                let mut reply = item("reply", "message", Some(&source));
                reply.role = Some("assistant".into());
                this.replace_timeline(vec![reply]);
                cx.notify();
            });
            cx.run_until_parked();
            let at = if table {
                let cell = cx.debug_bounds("md-cell-1-0").expect("link cell");
                gpui::point(cell.left() + px(15.), cell.center().y)
            } else {
                let row = cx.debug_bounds("timeline-row-reply").expect("reply");
                gpui::point(row.left() + px(5.), row.top() + px(10.))
            };
            right_click(cx, at);
            press(cx, "transcript-menu-copy-link");
            assert_eq!(
                cx.update(|_, app| app.read_from_clipboard().and_then(|item| item.text())),
                Some(url.to_owned()),
            );
        }
    }

    /// The subagent card shows one row per live `delegate` call, follows
    /// the tool each subagent runs, and empties when they end.
    #[gpui::test]
    fn test_subagent_card_tracks_live_delegates(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::AgentRunEvent;

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            assert!(this.render_subagents_card(cx).is_none());
            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::SubagentStarted {
                    id: "d1".to_string(),
                    task: "Review the parser".to_string(),
                    background: false,
                    external: None,
                },
                cx,
            );
            assert_eq!(this.subagents.len(), 1);
            assert!(this.render_subagents_card(cx).is_some());

            // A subagent of a task that is not on screen stays off it.
            this.handle_run_event(
                "s2",
                "r2",
                AgentRunEvent::SubagentStarted {
                    id: "d2".to_string(),
                    task: "Other task".to_string(),
                    background: true,
                    external: None,
                },
                cx,
            );
            assert_eq!(this.subagents.len(), 1);

            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::SubagentActivity {
                    id: "d1".to_string(),
                    tool: "Terminal: cargo test".to_string(),
                },
                cx,
            );
            assert_eq!(
                this.subagents[0]
                    .activity
                    .as_ref()
                    .map(SharedString::as_ref),
                Some("Terminal: cargo test")
            );
            // The same tool again changes nothing, so nothing repaints.
            assert!(!this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::SubagentActivity {
                    id: "d1".to_string(),
                    tool: "Terminal: cargo test".to_string(),
                },
                cx,
            ));

            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::SubagentFinished {
                    id: "d1".to_string(),
                },
                cx,
            );
            assert!(this.subagents.is_empty());
            assert!(this.render_subagents_card(cx).is_none());
        });
    }

    /// A turn that ends takes the subagents it was waiting for with it,
    /// but a background subagent keeps working and keeps its row.
    #[gpui::test]
    fn test_run_end_keeps_background_subagents(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal, AgentSubagent};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.active_runs.insert("s1".to_string(), "r1".to_string());
            for (id, background) in [("waited-for", false), ("in-background", true)] {
                this.handle_run_event(
                    "s1",
                    "r1",
                    AgentRunEvent::SubagentStarted {
                        id: id.to_string(),
                        task: id.to_string(),
                        background,
                        external: None,
                    },
                    cx,
                );
            }
            assert_eq!(this.subagents.len(), 2);

            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );
            assert_eq!(this.subagents.len(), 1);
            assert_eq!(this.subagents[0].id, "in-background");
            assert!(this.render_subagents_card(cx).is_some());

            // Opening the task later rebuilds the card from the runtime.
            this.set_subagents(
                vec![AgentSubagent {
                    id: "in-background".to_string(),
                    task: "Build the release".to_string(),
                    background: true,
                    elapsed_ms: 90_000,
                    activity: Some("Terminal: cargo build".to_string()),
                    external: None,
                }],
                cx,
            );
            assert_eq!(this.subagents.len(), 1);
            assert_eq!(
                this.subagents[0]
                    .activity
                    .as_ref()
                    .map(SharedString::as_ref),
                Some("Terminal: cargo build")
            );
            // An elapsed time already on screen is kept, so it cannot
            // jump backwards when the snapshot lands.
            assert!(this.subagents[0].started.elapsed() < std::time::Duration::from_secs(60));

            // An empty snapshot for a task with no subagent clears the card.
            this.set_subagents(Vec::new(), cx);
            assert!(this.subagents.is_empty());
            assert!(this.render_subagents_card(cx).is_none());
        });
    }

    #[gpui::test]
    fn subagents_card_starts_collapsed_and_toggles_per_session(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::AgentSubagent;

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.set_subagents(
                vec![AgentSubagent {
                    id: "maple-1".to_string(),
                    task: "Research protocols".to_string(),
                    background: true,
                    elapsed_ms: 1_000,
                    activity: Some("Searching".to_string()),
                    external: None,
                }],
                cx,
            );
            assert!(this.render_subagents_card(cx).is_some());
            assert!(!this.subagents_card_expanded());

            this.toggle_subagents_expanded(cx);
            assert!(this.subagents_card_expanded());

            // Another task starts collapsed independently.
            this.selected_session = Some("s2".to_string());
            assert!(!this.subagents_card_expanded());

            // Switching back keeps the first task expanded until collapsed again.
            this.selected_session = Some("s1".to_string());
            assert!(this.subagents_card_expanded());
            this.toggle_subagents_expanded(cx);
            assert!(!this.subagents_card_expanded());
        });
    }

    #[gpui::test]
    fn parent_finish_keeps_background_subagent_approval_cards(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{
            AgentLiveRowIdentity, AgentPermissionPrompt, AgentPermissionReason, AgentQuestion,
            AgentRunEvent, AgentRunTerminal, AgentSubagentPermission,
        };

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.active_runs.insert("s1".into(), "r1".into());
            this.pending_questions
                .push(crate::backend::PendingQuestion {
                    session_id: "s1".into(),
                    request_id: "q-parent".into(),
                    questions: vec![AgentQuestion {
                        id: "q".into(),
                        header: "Question".into(),
                        question: "Which file?".into(),
                        options: Vec::new(),
                        multi_select: false,
                        permission: None,
                    }],
                });
            this.pending_questions
                .push(crate::backend::PendingQuestion {
                    session_id: "s1".into(),
                    request_id: "q-subagent".into(),
                    questions: vec![AgentQuestion {
                        id: "permission".into(),
                        header: "Allow this action?".into(),
                        question: "Allow?".into(),
                        options: Vec::new(),
                        multi_select: false,
                        permission: Some(AgentPermissionPrompt {
                            reason: AgentPermissionReason::Uncertain,
                            tool: "bash".into(),
                            action: "touch file".into(),
                            call_id: None,
                            subagent: Some(AgentSubagentPermission {
                                row: AgentLiveRowIdentity {
                                    run_id: "external-maple-1".into(),
                                    occurrence: 1,
                                },
                                persisted: None,
                                name: "Ergo (maple-1)".into(),
                            }),
                            mode: None,
                        }),
                    }],
                });
            this.pending_questions
                .push(crate::backend::PendingQuestion {
                    session_id: "s1".into(),
                    request_id: "q-external".into(),
                    questions: vec![AgentQuestion {
                        id: "permission".into(),
                        header: "Allow this action?".into(),
                        question: "Allow?".into(),
                        options: Vec::new(),
                        multi_select: false,
                        permission: Some(AgentPermissionPrompt {
                            reason: AgentPermissionReason::Uncertain,
                            tool: "bash".into(),
                            action: "git status".into(),
                            call_id: None,
                            subagent: None,
                            mode: None,
                        }),
                    }],
                });

            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );

            let remaining: Vec<&str> = this
                .pending_questions
                .iter()
                .map(|question| question.request_id.as_str())
                .collect();
            assert_eq!(remaining, vec!["q-subagent", "q-external"]);
        });
    }

    /// A snapshot describes the moment it was asked for. A row that an
    /// event added while the snapshot was in flight must survive it;
    /// nothing re-creates a wiped row until the task is reopened.
    #[gpui::test]
    fn test_stale_subagent_snapshot_cannot_wipe_a_live_row(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::AgentRunEvent;

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let requested_at = this.subagent_epoch;
            // The delegate fires while the snapshot is still in flight.
            this.handle_run_event(
                "s1",
                "r1",
                AgentRunEvent::SubagentStarted {
                    id: "d1".to_string(),
                    task: "Review the parser".to_string(),
                    background: false,
                    external: None,
                },
                cx,
            );
            // The snapshot predates the row, so it must not remove it.
            this.apply_subagent_snapshot(requested_at, Vec::new(), cx);
            assert_eq!(this.subagents.len(), 1);

            // A snapshot from the current epoch is authoritative.
            let requested_at = this.subagent_epoch;
            this.apply_subagent_snapshot(requested_at, Vec::new(), cx);
            assert!(this.subagents.is_empty());
        });
    }

    /// Elapsed times read as minutes and seconds, and add hours only
    /// when a subagent has worked that long.
    #[test]
    fn test_subagent_elapsed_reads_as_a_clock() {
        use crate::ui::chat::transcript::format_subagent_elapsed;
        use std::time::Duration;

        assert_eq!(format_subagent_elapsed(Duration::from_secs(7)), "0:07");
        assert_eq!(format_subagent_elapsed(Duration::from_secs(605)), "10:05");
        assert_eq!(
            format_subagent_elapsed(Duration::from_secs(3661)),
            "1:01:01"
        );
    }

    /// The pinned plan tracks the newest todo_write list: it follows
    /// incoming items in order, and a loaded history uses its last list.
    #[gpui::test]
    fn test_plan_follows_latest_todo_list(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            assert!(this.plan.is_empty());
            assert!(this.render_plan_card(cx).is_none());
            this.apply_incoming_item(
                "s1",
                todo_item(
                    "t1",
                    serde_json::json!([{ "content": "one", "status": "in_progress" }]),
                ),
                cx,
            );
            assert_eq!(this.plan.len(), 1);
            assert_eq!(this.plan[0].status, PlanStatus::InProgress);
            // A plain tool call leaves the plan alone.
            this.apply_incoming_item("s1", item("x", "tool", None), cx);
            assert_eq!(this.plan.len(), 1);
            this.apply_incoming_item(
                "s1",
                todo_item(
                    "t2",
                    serde_json::json!([
                        { "content": "one", "status": "completed" },
                        { "content": "two", "status": "pending" }
                    ]),
                ),
                cx,
            );
            assert_eq!(this.plan.len(), 2);
            assert_eq!(this.plan[0].status, PlanStatus::Completed);
            assert!(this.render_plan_card(cx).is_some());

            this.replace_timeline(vec![
                todo_item("a", serde_json::json!([{ "content": "old" }])),
                item("b", "message", Some("hi")),
                todo_item(
                    "c",
                    serde_json::json!([{ "content": "new" }, { "content": "newer" }]),
                ),
            ]);
            assert_eq!(this.plan.len(), 2);
            assert_eq!(this.plan[0].content.as_ref(), "new");
            this.replace_timeline(Vec::new());
            assert!(this.plan.is_empty());
        });
    }

    /// A plan the run finishes keeps its card for a beat, then the card
    /// goes and the list stays in the transcript. A finished plan from
    /// history, a repeat of it, or an empty list shows no card.
    #[gpui::test]
    fn test_finished_plan_leaves_the_card(cx: &mut TestAppContext) {
        let screen = screen(cx);
        let done = serde_json::json!([
            { "content": "one", "status": "completed" },
            { "content": "two", "status": "completed" }
        ]);
        screen.update(cx, |this, cx| {
            this.apply_incoming_item(
                "s1",
                todo_item(
                    "t1",
                    serde_json::json!([
                        { "content": "one", "status": "completed" },
                        { "content": "two", "status": "in_progress" }
                    ]),
                ),
                cx,
            );
            assert!(this.render_plan_card(cx).is_some());
            this.apply_incoming_item("s1", todo_item("t2", done.clone()), cx);
            assert!(this.render_plan_card(cx).is_some());
        });
        cx.executor().advance_clock(PLAN_DONE_HOLD);
        cx.run_until_parked();
        screen.update(cx, |this, cx| {
            assert!(this.render_plan_card(cx).is_none());
            assert_eq!(this.navigable_timeline_ids(), vec!["t2".to_string()]);
            this.apply_incoming_item("s1", todo_item("t3", done.clone()), cx);
            assert!(this.render_plan_card(cx).is_none());

            this.replace_timeline(vec![todo_item("a", done.clone())]);
            assert!(this.render_plan_card(cx).is_none());

            this.apply_incoming_item(
                "s1",
                todo_item("t4", serde_json::json!([{ "content": "next" }])),
                cx,
            );
            assert!(this.render_plan_card(cx).is_some());
            this.apply_incoming_item("s1", todo_item("t5", serde_json::json!([])), cx);
            assert!(this.render_plan_card(cx).is_none());
        });
    }

    /// A persisted settings file must shape a freshly built chat screen:
    /// tool cards collapsed without visiting the settings screen first.
    #[gpui::test]
    fn test_constructor_reads_persisted_defaults(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let _guard = SETTINGS_LOCK.lock();
        let previous = crate::settings::load_settings();
        let directory = tempfile::tempdir().unwrap();
        let store = Arc::new(
            maple_agent::store::Store::open(maple_agent::store::StorePaths::new(directory.path()))
                .unwrap(),
        );
        // Settings an earlier build saved may still hold the retired web
        // default, which is ignored.
        store
            .set_app_setting(
                "ui",
                &serde_json::json!({"tool_details":false,"default_web_enabled":false}),
                1,
            )
            .unwrap();
        crate::settings::install_test_store(store);
        // This gpui's test scheduler flags activity on other threads unless
        // parking is allowed; the backend runtime and attachment worker run on tokio.
        cx.executor().allow_parking();
        let screen = cx.new(|cx| {
            ChatScreen::new_inner_for_test(
                std::sync::Arc::new(
                    crate::backend::AgentBackend::for_test(
                        "http://127.0.0.1:9".to_string(),
                        String::new(),
                    )
                    .expect("backend"),
                ),
                "user".to_string(),
                cx,
            )
        });
        crate::settings::install_test_settings(previous);
        screen.update(cx, |this, _cx| {
            assert!(!this.tool_details);
        });
    }

    #[gpui::test]
    fn test_archived_tasks_leave_the_sections(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Live"), summary("s2", "Old")];
            this.sessions[1].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert_eq!(this.archived_indices(cx), vec![1]);

            this.sessions[0].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            assert!(this.sidebar_active(cx).is_empty());
            assert_eq!(this.archived_indices(cx), vec![0, 1]);
        });
    }

    #[gpui::test]
    fn test_timeline_appends_streamed_text(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            this.apply_timeline_item("s1", item("m1", "message", Some("Hel")));
            this.apply_timeline_item(
                "s1",
                AgentTimelineItem {
                    merge: "append".to_string(),
                    ..item("m1", "message", Some("lo"))
                },
            );
            assert_eq!(this.timeline.len(), 1);
            assert_eq!(this.timeline[0].text.as_deref(), Some("Hello"));
        });
    }

    #[gpui::test]
    fn test_timeline_field_merge_keeps_prior_payloads(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            let mut tool = item("t1", "tool", None);
            tool.title = Some("edit".to_string());
            tool.input = Some(serde_json::json!({"edits": []}));
            this.apply_timeline_item("s1", tool);
            // Completion row carries only a status; fields must survive.
            this.apply_timeline_item(
                "s1",
                AgentTimelineItem {
                    status: Some("completed".to_string()),
                    ..item("t1", "tool", None)
                },
            );
            assert_eq!(this.timeline.len(), 1);
            assert_eq!(this.timeline[0].title.as_deref(), Some("edit"));
            assert!(this.timeline[0].input.is_some());
            assert_eq!(this.timeline[0].status.as_deref(), Some("completed"));
        });
    }

    #[gpui::test]
    fn test_events_from_other_sessions_are_ignored(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = AgentServiceEvent::TimelineItem {
            session_id: "other".to_string(),
            run_id: None,
            item: item("m9", "message", Some("alien")),
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            assert!(this.timeline.is_empty());
            // The revision still moves so a snapshot load of that session
            // in flight retries instead of applying a stale snapshot.
            assert_eq!(this.timeline_revisions.get("other"), Some(&1));
            assert!(!this.timeline_revisions.contains_key("s1"));
            this.handle_run_event(
                "other",
                "run-1",
                maple_agent::agent::AgentRunEvent::TimelineItem(item(
                    "m10",
                    "message",
                    Some("more"),
                )),
                cx,
            );
            assert_eq!(this.timeline_revisions.get("other"), Some(&2));
            assert!(this.timeline.is_empty());
        });
    }

    #[gpui::test]
    fn test_session_upsert_never_duplicates(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.upsert_session(summary("s1", "A"), cx);
            this.upsert_session(summary("s1", "A2"), cx);
            this.upsert_session(summary("s2", "B"), cx);
            assert_eq!(this.sessions.len(), 2);
            // New sessions prepend; updates happen in place.
            assert_eq!(this.sessions[0].title, "B");
            assert_eq!(this.sessions[1].title, "A2");
        });
    }

    fn one_question(id: &str, text: &str) -> AgentServiceEvent {
        AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: format!("req-{id}"),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: id.to_string(),
                header: "Question".to_string(),
                question: text.to_string(),
                options: Vec::new(),
                permission: None,
            }],
        }
    }

    #[gpui::test]
    fn recovery_snapshot_replaces_old_host_revisions_and_reconciles_live_events(
        cx: &mut TestAppContext,
    ) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut old = item("reply", "message", Some("old partial"));
            old.revision = 900;
            this.replace_timeline(vec![old]);
            this.snapshot_revision = 900;
            this.active_runs.insert("s1".into(), "old-run".into());
            this.handle_service_event(one_question("old", "old question"), cx);
            this.handle_service_event(AgentServiceEvent::HostReconnecting, cx);
            assert!(this.host_recovery.unavailable);
            // Model a subscribed replacement host and updates arriving while
            // its snapshot is in flight. The new host starts revisions at 1.
            this.host_recovery.events = Some(Vec::new());
            let mut latest = item("reply", "message", Some("new complete reply"));
            latest.revision = 3;
            this.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: None,
                    item: latest.clone(),
                },
                cx,
            );
            this.handle_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "req-current".into(),
                },
                cx,
            );
            let events = this.host_recovery.events.take().unwrap();
            let mut snapshot_row = latest.clone();
            snapshot_row.revision = 2;
            snapshot_row.text = Some("new partial".into());
            let selected = summary("s1", "Recovered title");
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: None,
                        recent_roots: Vec::new(),
                        latest: None,
                        sessions: vec![selected.clone()],
                        questions: vec![one_question("current", "new question")],
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: true,
                        project_root: None,
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: Some(maple_agent::agent::AgentSessionDetail {
                        timeline_revision: 2,
                        session: selected,
                        timeline: vec![snapshot_row],
                        mcp_errors: Vec::new(),
                        queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                            revision: 1,
                            items: vec![maple_agent::agent::AgentQueuedMessage {
                                queue_id: "queued".into(),
                                message_id: "queued-message".into(),
                                session_id: "s1".into(),
                                text: "pending message".into(),
                                attachments: Vec::new(),
                                created_ms: 0,
                            }],
                        },
                    }),
                },
                this.selection_generation,
                cx,
            );
            this.handle_service_events(events, cx);
            assert_eq!(this.timeline.len(), 1);
            assert_eq!(this.timeline[0].text.as_deref(), Some("new complete reply"));
            assert_eq!(this.timeline[0].revision, 3);
            assert!(this.active_runs.is_empty());
            assert!(
                this.pending_questions.is_empty(),
                "resolved questions must not reappear"
            );
            assert_eq!(this.queue[0].text, "pending message");
            assert_eq!(this.sessions[0].title, "Recovered title");
            this.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: None,
                    item: latest,
                },
                cx,
            );
            assert_eq!(
                this.timeline.len(),
                1,
                "snapshot/event overlap must not duplicate rows"
            );
        });
    }

    #[gpui::test]
    fn store_maintenance_preserves_the_draft_and_cancels_an_unsent_catalog_wait(
        cx: &mut TestAppContext,
    ) {
        let (chat, cx) = chat_window(cx, |this, _| {
            this.booting = false;
        });
        chat.update(cx, |this, cx| {
            this.fill_empty_composer("keep this unsent draft", cx);
            this.session_setup_pending = true;
            this.first_send_waiting_for_mcp = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "keep this unsent draft".into(),
                steer: false,
            });
            this.begin_store_maintenance(cx);
            let epoch = this.host_recovery.epoch;
            this.begin_store_maintenance(cx);
            assert_eq!(
                this.host_recovery.epoch, epoch,
                "duplicate barriers coalesce"
            );
            assert!(this.host_recovery.unavailable);
            assert!(this.booting);
            assert!(!this.first_send_waiting_for_mcp);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            this.handle_service_event(AgentServiceEvent::HostReconnected, cx);
            assert!(
                this.host_recovery.events.is_none(),
                "wait for verified Open"
            );
            this.send_inner(cx);
            assert!(
                this.pending_first_send.is_none(),
                "maintenance cannot submit a draft"
            );
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("keep this unsent draft")
            );
        });
    }

    #[gpui::test]
    fn reconnecting_keeps_composer_text_and_bounds_snapshot_event_buffer(cx: &mut TestAppContext) {
        let (screen, cx) = chat_window(cx, |this, _| {
            this.booting = false;
        });
        screen.update(cx, |this, cx| {
            this.fill_empty_composer("do not automatically send this", cx);
            this.handle_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.send_inner(cx);
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("do not automatically send this")
            );
            assert!(!this.session_setup_pending);
            this.host_recovery.events = Some(Vec::new());
            for _ in 0..300 {
                this.handle_service_event(
                    AgentServiceEvent::QuestionResolved {
                        request_id: "fixture".into(),
                    },
                    cx,
                );
            }
            assert_eq!(this.host_recovery.events.as_ref().unwrap().len(), 256);
            assert!(this.host_recovery.overflow);
        });
    }

    #[gpui::test]
    fn reconnecting_shows_only_the_header_spinner(cx: &mut TestAppContext) {
        let (screen, cx) = chat_window(cx, |this, _| {
            this.booting = false;
        });
        assert_eq!(cx.debug_bounds("host-reconnecting"), None);
        // A saved task's top bar names neither the task nor its folder: the
        // sidebar lists it under its project.
        for absent in ["header-title", "root-picker"] {
            assert_eq!(cx.debug_bounds(absent), None, "{absent}");
        }
        let slot = cx.debug_bounds("navigation-loading-slot").unwrap();
        screen.update(cx, |this, cx| {
            assert_eq!(this.host_reconnect_status(), None);
            this.handle_service_event(AgentServiceEvent::HostReconnecting, cx);
            assert!(
                this.host_reconnect_status()
                    .unwrap()
                    .contains("Reconnecting")
            );
            assert!(this.runtime_error.is_none());
            // A call the drop cut off adds no row of its own.
            this.notice = Some("The Maple host disconnected. Reconnect before retrying.".into());
            assert!(this.render_notice(cx).is_none());
            this.notice = Some(UiText::context(
                "chat-answer-failed",
                "message",
                UiText::Raw("The Maple host disconnected. Reconnect before retrying.".into()),
            ));
            assert!(
                this.render_notice(cx).is_some(),
                "an interrupted action must remain visible"
            );
            this.notice = None;

            this.notice = None;
            cx.notify();
        });
        cx.run_until_parked();
        let spinner = cx.debug_bounds("host-reconnecting").expect("the spinner");
        let header = cx.debug_bounds("chat-header").unwrap();
        // 14 px of icon in 4 px of hover room, the icon on the row's gutter.
        assert_eq!(spinner.size.width, px(22.));
        assert_eq!(
            spinner.right(),
            header.right() - px(8.),
            "the row's far end"
        );
        assert_eq!(cx.debug_bounds("navigation-loading-slot"), Some(slot));

        // Hovering is how to find out what is going on, and the tooltip
        // stays on screen although the spinner is at the window's edge.
        cx.simulate_mouse_move(spinner.center(), None, gpui::Modifiers::default());
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(600));
        cx.run_until_parked();
        let tooltip = cx.debug_bounds("tooltip").expect("the tooltip");
        assert!(tooltip.right() <= px(1200.), "{tooltip:?}");
        assert!(tooltip.left() >= px(0.), "{tooltip:?}");

        screen.update(cx, |this, cx| {
            // Refused actions stay quiet too, and lose nothing. The fixture's
            // unreachable API can raise a notice of its own at any point, so
            // start from none inside this update.
            this.notice = None;
            this.fill_empty_composer("send this after the reconnect", cx);
            this.send_inner(cx);
            this.select_session("another-task", cx);
            assert_eq!(this.notice, None);
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("send this after the reconnect")
            );

            // The socket is back and history is reloading.
            this.host_recovery.events = Some(Vec::new());
            assert!(this.host_reconnect_status().unwrap().contains("Refreshing"));
            this.host_recovery.events = None;

            // Everything else still shows, and an outcome that needs the
            // user stops the spinner rather than turning beside its banner.
            this.notice = Some("Conversation compacted".into());
            assert!(this.render_notice(cx).is_some());
            this.runtime_error = Some("Could not reload host state".into());
            assert_eq!(this.host_reconnect_status(), None);
            this.runtime_error = None;
            this.handle_service_event(AgentServiceEvent::HostDisconnected, cx);
            assert_eq!(this.host_reconnect_status(), None);
            assert!(this.runtime_error.is_some());
        });
    }

    #[gpui::test]
    fn test_question_event_sets_pending_card(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            assert!(this.pending_questions.is_empty());
            this.handle_service_event(one_question("color", "Favorite color?"), cx);
            let question = this.pending_questions.first().expect("question set");
            assert_eq!(question.questions.len(), 1);
            assert_eq!(question.questions[0].id, "color");
            assert!(this.pending_question_input.is_some());
        });
    }

    /// A permission request about the call with id `call`. `None` is a
    /// request from a host that names no call.
    fn permission_event(request_id: &str, call: Option<&str>) -> AgentServiceEvent {
        AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: request_id.to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: "permission".to_string(),
                header: "Allow this action?".to_string(),
                question: "This pushes.\n\ngit push".to_string(),
                options: ["Allow once", "Deny"]
                    .map(|label| maple_agent::agent::AgentQuestionOption {
                        label: label.to_string(),
                        description: String::new(),
                    })
                    .to_vec(),
                permission: Some(maple_agent::agent::AgentPermissionPrompt {
                    call_id: call.map(str::to_owned),
                    subagent: None,
                    reason: maple_agent::agent::AgentPermissionReason::SendsOut,
                    tool: "bash".to_string(),
                    action: "git push".to_string(),
                    mode: None,
                }),
            }],
        }
    }

    /// A permission card names the mode its request came from, which the
    /// task may have left while it waits; from a host that does not say,
    /// none, since the mode in force may not be the one that asked.
    #[gpui::test]
    fn a_permission_card_names_the_mode_that_asked(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        const READ_ONLY_ASKED: &str =
            "question-card-mode-hint: Read only asks before actions like this";
        const AUTO_ASKED: &str = "question-card-mode-hint: Auto asks before actions like this";
        for asked in [Some(AgentPermissionMode::ReadOnly), None] {
            let (_chat, cx) = chat_window(cx, |this, cx| {
                this.replace_timeline(vec![user_item("u1", "hi")]);
                // The task is in Auto now; Read only judged the call.
                this.permission_mode = AgentPermissionMode::Auto;
                let mut event = permission_event("asked", Some("call"));
                if let AgentServiceEvent::Question { questions, .. } = &mut event
                    && let Some(prompt) = questions[0].permission.as_mut()
                {
                    prompt.mode = asked;
                }
                this.handle_service_event(event, cx);
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(cx.debug_bounds("question-card").is_some(), "the card shows");
            assert!(
                cx.debug_bounds(AUTO_ASKED).is_none(),
                "the mode in force now did not ask: {asked:?}"
            );
            assert_eq!(
                cx.debug_bounds(READ_ONLY_ASKED).is_some(),
                asked.is_some(),
                "the card names the mode that asked, when the host says"
            );
        }
    }

    #[gpui::test]
    fn permission_waits_for_host_acceptance_and_preserves_an_unsent_answer(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.handle_service_event(permission_event("pending", None), cx);
            this.toggle_question_option(0, 1, cx);
            assert_eq!(this.pending_questions.len(), 1);
            assert!(this.step_permissions.is_empty());

            this.finish_question_answer(
                "pending".into(),
                Some(("call".into(), false)),
                Ok(false),
                cx,
            );
            assert_eq!(this.pending_questions.len(), 1);
            assert!(this.step_permissions.is_empty());
            this.finish_question_answer(
                "pending".into(),
                Some(("call".into(), false)),
                Err(UiFailure::Local("test answer failed", "connection lost")),
                cx,
            );
            assert_eq!(this.pending_questions.len(), 1);
            assert!(this.step_permissions.is_empty());
            assert!(this.question_selected.contains_key(&0));

            this.finish_question_answer(
                "pending".into(),
                Some(("call".into(), false)),
                Ok(true),
                cx,
            );
            assert!(this.pending_questions.is_empty());
            assert_eq!(this.step_permissions.get("call"), Some(&false));
        });
    }

    #[gpui::test]
    fn a_failed_batch_answer_keeps_every_step_and_the_current_draft(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.handle_service_event(one_question("first", "First question"), cx);
            this.pending_questions[0]
                .questions
                .push(maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "second".into(),
                    header: "Second".into(),
                    question: "Second question".into(),
                    options: Vec::new(),
                    permission: None,
                });
            let input = this.pending_question_input.clone().expect("first answer");
            input.update(cx, |input, cx| input.set_text("first response", cx));
            this.submit_question(cx);
            assert_eq!(this.question_step, 1);
            input.update(cx, |input, cx| input.set_text("second response", cx));

            // Exercise the real final submission path, then deliver a
            // transport failure through the same callback it uses.
            this.submit_question(cx);
            this.finish_question_answer(
                "req-first".into(),
                None,
                Err(UiFailure::Local("test answer failed", "connection lost")),
                cx,
            );
            assert_eq!(this.question_step, 1);
            assert_eq!(
                this.question_step_answers,
                std::collections::HashMap::from([
                    (0, vec!["first response".to_owned()]),
                    (1, vec!["second response".to_owned()]),
                ])
            );
            assert_eq!(input.read(cx).text(), "second response");
            assert_eq!(this.pending_questions.len(), 1);

            let answers =
                serde_json::from_str::<serde_json::Value>(&this.composed_question_answer(cx))
                    .expect("composed retry");
            assert_eq!(answers["answers"]["first"]["answers"][0], "first response");
            assert_eq!(
                answers["answers"]["second"]["answers"][0],
                "second response"
            );
            this.finish_question_answer("req-first".into(), None, Ok(true), cx);
            assert!(this.question_step_answers.is_empty());
            assert_eq!(this.question_step, 0);
            assert!(this.pending_questions.is_empty());
            assert!(this.pending_question_input.is_none());
        });
    }

    #[gpui::test]
    fn typed_allow_once_records_allow_only_after_acceptance(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            let tool = AgentTimelineItem {
                id: "push".into(),
                call_id: Some("functions.bash:0".into()),
                item_type: "tool".into(),
                status: Some("running".into()),
                label: Some(maple_agent::agent::AgentTimelineLabel {
                    kind: "tool".into(),
                    name: Some("bash".into()),
                    detail: Some("git push".into()),
                }),
                input: Some(serde_json::json!({"command": "git push"})),
                ..item("push", "tool", None)
            };
            this.replace_timeline(vec![user_item("user", "push it"), tool]);
            this.handle_service_event(permission_event("typed", Some("functions.bash:0")), cx);
            let input = this.pending_question_input.clone().expect("answer field");
            input.update(cx, |input, cx| input.set_text("Allow once", cx));
            let answer = this.composed_question_answer(cx);
            let permission = this.permission_answer_intent(&answer);
            assert_eq!(permission, Some(("push".into(), true)));
            this.answer_question(answer, cx);
            assert!(this.step_permissions.is_empty());
            assert_eq!(input.read(cx).text(), "Allow once");
            this.finish_question_answer("typed".into(), permission, Ok(true), cx);
            assert_eq!(this.step_permissions.get("push"), Some(&true));
            assert!(this.pending_questions.is_empty());
        });
    }

    #[gpui::test]
    fn stale_question_answers_do_not_cross_into_the_next_request(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let batch = AgentServiceEvent::Question {
            session_id: "s1".into(),
            request_id: "first-request".into(),
            questions: vec![
                maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "first".into(),
                    header: "First".into(),
                    question: "First question".into(),
                    options: Vec::new(),
                    permission: None,
                },
                maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "second".into(),
                    header: "Second".into(),
                    question: "Second question".into(),
                    options: Vec::new(),
                    permission: None,
                },
            ],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(batch, cx);
            this.question_step = 1;
            this.question_step_answers
                .insert(0, vec!["an answer from the other card".into()]);
            this.question_selected.insert(
                1,
                QuestionSelection {
                    cursor: Some(0),
                    picked: BTreeSet::from([0]),
                },
            );
            let old_input = this.pending_question_input.clone().expect("answer input");
            old_input.update(cx, |input, cx| input.set_text("stale draft", cx));
            this.handle_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "unrelated-request".into(),
                },
                cx,
            );
            assert_eq!(old_input.read(cx).text(), "stale draft");
            this.handle_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "first-request".into(),
                },
                cx,
            );
            assert_eq!(this.question_step, 0);
            assert!(this.question_step_answers.is_empty());
            assert!(this.question_selected.is_empty());
            assert!(this.pending_question_input.is_none());

            this.handle_service_event(one_question("next", "fresh question"), cx);
            let new_input = this.pending_question_input.clone().expect("fresh input");
            new_input.update(cx, |input, cx| input.set_text("new answer", cx));
            this.handle_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "another-unrelated-request".into(),
                },
                cx,
            );
            assert_eq!(new_input.read(cx).text(), "new answer");
            this.finish_question_answer("first-request".into(), None, Ok(true), cx);
            assert_eq!(new_input.read(cx).text(), "new answer");
        });
    }

    /// A click answers a permission card at once. Moving the keyboard
    /// selection does not: walking past Allow must not allow anything.
    #[gpui::test]
    fn test_only_a_click_answers_a_permission_card(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".to_string());
            this.handle_service_event(permission_event("p1", None), cx);
            this.focus_question_option(0, 0, cx);
            this.focus_question_option(0, 1, cx);
            assert_eq!(this.pending_questions.len(), 1, "moving answers nothing");
            this.toggle_question_option(0, 0, cx);
            assert_eq!(this.pending_questions.len(), 1, "wait for acceptance");
            this.finish_question_answer("p1".into(), None, Ok(true), cx);
            assert!(this.pending_questions.is_empty());
        });
    }

    /// A permission request marks the call it names while that call still
    /// runs, and that call keeps what the user answered.
    #[gpui::test]
    fn test_a_call_keeps_what_the_user_said_to_its_permission_request(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".to_string());
            let call = |id: &str, call_id: &str, status: &str, command: &str| AgentTimelineItem {
                status: Some(status.to_string()),
                call_id: Some(call_id.to_string()),
                label: Some(maple_agent::agent::AgentTimelineLabel {
                    kind: "tool".to_string(),
                    name: Some("bash".to_string()),
                    detail: Some(command.to_string()),
                }),
                input: Some(serde_json::json!({ "command": command })),
                ..item(id, "tool", None)
            };
            // One reply made these calls. All are on screen as running
            // before any is asked about.
            this.replace_timeline(vec![
                user_item("u1", "Push it"),
                call("read", "functions.bash:0", "completed", "cat notes.txt"),
                call("push", "functions.bash:1", "running", "git push"),
                call("list", "functions.bash:2", "running", "ls"),
            ]);
            assert_eq!(this.waiting_step(), None, "nothing waits before a request");

            this.handle_service_event(permission_event("p1", Some("functions.bash:1")), cx);
            assert_eq!(
                this.waiting_step(),
                Some(2),
                "the request marks the call it names, not the newest"
            );
            this.toggle_question_option(0, 0, cx);
            this.finish_question_answer("p1".into(), Some(("push".into(), true)), Ok(true), cx);
            assert_eq!(this.step_permissions.get("push"), Some(&true));

            // Some providers number calls per reply, so a later reply can
            // reuse an id: the newest row with it is the call that waits,
            // and the earlier answer stays.
            this.apply_incoming_item(
                "s1",
                call("again", "functions.bash:1", "running", "git push"),
                cx,
            );
            this.handle_service_event(permission_event("p2", Some("functions.bash:1")), cx);
            assert_eq!(this.waiting_step(), Some(4));
            this.toggle_question_option(0, 1, cx);
            this.finish_question_answer("p2".into(), Some(("again".into(), false)), Ok(true), cx);
            assert_eq!(this.step_permissions.get("again"), Some(&false));
            assert_eq!(this.step_permissions.get("push"), Some(&true));

            // Two calls that would run the same command: the id decides.
            this.apply_incoming_item(
                "s1",
                call("third", "functions.bash:3", "running", "git push"),
                cx,
            );
            this.apply_incoming_item(
                "s1",
                call("fourth", "functions.bash:4", "running", "git push"),
                cx,
            );
            this.handle_service_event(permission_event("p3", Some("functions.bash:3")), cx);
            assert_eq!(this.waiting_step(), Some(5));
            let permission = this.permission_answer_intent("Allow once");
            assert_eq!(permission, Some(("third".into(), true)));
            this.finish_question_answer("p3".into(), permission, Ok(true), cx);
            assert_eq!(this.step_permissions.get("third"), Some(&true));
            assert!(!this.step_permissions.contains_key("fourth"));

            // A host from before call ids names no call: no row is marked,
            // and no row keeps the answer.
            this.handle_service_event(permission_event("p4", None), cx);
            assert_eq!(this.waiting_step(), None);
            assert_eq!(this.permission_answer_intent("Allow once"), None);
        });
    }

    #[gpui::test]
    fn repeated_child_approvals_mark_the_same_row_without_settling_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            let identity = maple_agent::agent::AgentLiveRowIdentity {
                run_id: "external-maple-1".into(),
                occurrence: 2,
            };
            let stored = maple_agent::agent::AgentPersistedRowIdentity {
                task_id: "s1".into(),
                rows_epoch: 1,
                row_seq: 2,
                update_seq: 3,
            };
            let row = AgentTimelineItem {
                status: Some("running".into()),
                live: Some(identity.clone()),
                ..item("child-turn", "tool", None)
            };
            this.replace_timeline(vec![user_item("u1", "Delegate"), row.clone()]);
            assert!(!this.is_run_active());

            let child_permission = |request_id| {
                let mut event = permission_event(request_id, None);
                let AgentServiceEvent::Question { questions, .. } = &mut event else {
                    unreachable!()
                };
                questions[0].permission.as_mut().unwrap().subagent =
                    Some(maple_agent::agent::AgentSubagentPermission {
                        row: identity.clone(),
                        persisted: Some(stored.clone()),
                        name: "Maple (maple-1)".into(),
                    });
                event
            };
            this.handle_service_event(child_permission("first"), cx);
            assert_eq!(this.waiting_step(), Some(1));
            assert_eq!(
                this.step_asked(1, this.waiting_step()),
                Some(step::Asked::Waiting)
            );
            let prompt = this.current_permission().unwrap();
            assert!(
                transcript::permission_card_label(prompt, &this.messages)
                    .contains("Maple (maple-1)")
            );
            let decision = this.permission_answer_intent("Deny");
            assert_eq!(decision, None);
            this.finish_question_answer("first".into(), decision, Ok(true), cx);
            assert_eq!(this.step_asked(1, this.waiting_step()), None);

            this.apply_incoming_item(
                "s1",
                AgentTimelineItem {
                    persisted: Some(stored.clone()),
                    ..row
                },
                cx,
            );
            assert_eq!(this.timeline[1].id, "stored:s1:1:2");
            // The background launcher's completion also updates the stored
            // row, using its own live identity and a newer update sequence.
            this.apply_incoming_item(
                "s1",
                AgentTimelineItem {
                    status: Some("completed".into()),
                    live: Some(maple_agent::agent::AgentLiveRowIdentity {
                        run_id: "parent-run".into(),
                        occurrence: 5,
                    }),
                    persisted: Some(maple_agent::agent::AgentPersistedRowIdentity {
                        update_seq: 4,
                        ..stored.clone()
                    }),
                    ..item("child-turn", "tool", None)
                },
                cx,
            );
            this.handle_service_event(child_permission("second"), cx);
            assert_eq!(
                this.step_asked(1, this.waiting_step()),
                Some(step::Asked::Waiting)
            );
            let decision = this.permission_answer_intent("Allow once");
            this.finish_question_answer("second".into(), decision, Ok(true), cx);
            assert!(this.step_permissions.is_empty());
        });
    }

    /// A permission card and its notification are worded in the interface's
    /// language, and the answer stays the runtime's label in any language.
    #[gpui::test]
    fn test_a_permission_card_and_its_notification_follow_the_language(_cx: &mut TestAppContext) {
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let AgentServiceEvent::Question { questions, .. } = permission_event("p3", None) else {
            unreachable!()
        };
        let entry = &questions[0];
        let prompt = entry.permission.as_ref().unwrap();
        for (locale, allow, deny, body) in [
            (
                "es",
                "Permitir una vez",
                "Rechazar",
                "Esto envía o publica algo fuera de esta computadora.\ngit push",
            ),
            (
                "en",
                "Allow once",
                "Deny",
                "This sends or publishes something outside this computer.\ngit push",
            ),
        ] {
            crate::ui::i18n::apply_preference(Some(locale));
            assert_eq!(
                crate::ui::chat::transcript::question_option_label(entry, 0).as_ref(),
                allow
            );
            assert_eq!(
                crate::ui::chat::transcript::question_option_label(entry, 1).as_ref(),
                deny
            );
            assert_eq!(
                crate::ui::chat::transcript::permission_notification_body(prompt),
                body
            );
            assert_eq!(
                entry.options[0].label, "Allow once",
                "the answer never changes"
            );
        }
    }

    /// The answer stays the label the runtime gave, whatever language the
    /// card shows it in.
    #[gpui::test]
    fn test_a_permission_answer_keeps_the_runtime_label(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".to_string());
            this.handle_service_event(permission_event("p2", None), cx);
            this.select_question_option(0, 0, cx);
            let answer = this.composed_question_answer(cx);
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["answers"]["permission"]["answers"][0], "Allow once");
            // The host's gate reads the card's answer as allowing, as the
            // card itself records it.
            assert!(maple_agent::agent::permission_answer_allows(&answer));
            this.select_question_option(0, 1, cx);
            let answer = this.composed_question_answer(cx);
            assert!(!maple_agent::agent::permission_answer_allows(&answer));
        });
    }

    /// Clicking a new task's mode chip keeps the pick for the task and for
    /// the next new task; a task's own chip changes only that task.
    #[gpui::test]
    fn test_a_new_task_starts_in_the_mode_last_picked_for_one(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use maple_agent::agent::AgentPermissionMode;
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = true;
            this.permission_mode = AgentPermissionMode::default();
            this.new_task_permission_mode = AgentPermissionMode::default();
            assert_eq!(this.permission_mode, AgentPermissionMode::Auto);

            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            assert_eq!(this.new_task_permission_mode, AgentPermissionMode::ReadOnly);
            let created = summary("new", "New");
            assert_eq!(
                this.new_session_changes(&created, &[]).mode,
                Some(AgentPermissionMode::ReadOnly),
                "the new task is told the chip's mode"
            );

            this.selected_session = Some("task".to_string());
            this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);
            assert_eq!(
                this.new_task_permission_mode,
                AgentPermissionMode::ReadOnly,
                "an existing task's chip leaves the default alone"
            );
        });
    }

    #[gpui::test]
    fn test_question_options_select_and_compose(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: "q2".to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: "pick".to_string(),
                header: "Pick".to_string(),
                question: "Pick one".to_string(),
                options: vec![
                    maple_agent::agent::AgentQuestionOption {
                        label: "A".to_string(),
                        description: "First".to_string(),
                    },
                    maple_agent::agent::AgentQuestionOption {
                        label: "B".to_string(),
                        description: "Second".to_string(),
                    },
                ],
                permission: None,
            }],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            // Repicking replaces the selection (single-select).
            this.select_question_option(0, 1, cx);
            this.select_question_option(0, 0, cx);
            let answer = this.composed_question_answer(cx);
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["answers"]["pick"]["answers"][0], "A");
        });
    }

    #[gpui::test]
    fn test_question_card_folds_without_answering(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let question = |request_id: &str| AgentServiceEvent::Question {
                session_id: "s1".into(),
                request_id: request_id.into(),
                questions: vec![maple_agent::agent::AgentQuestion {
                    id: "pick".into(),
                    header: "Duplicate row".into(),
                    question: "Consolidate?".into(),
                    multi_select: false,
                    options: ["Yes", "No"]
                        .into_iter()
                        .map(|label| maple_agent::agent::AgentQuestionOption {
                            label: label.into(),
                            description: String::new(),
                        })
                        .collect(),
                    permission: None,
                }],
            };
            this.handle_service_event(question("first"), cx);
            this.toggle_question_collapsed(cx);
            assert!(this.question_collapsed);
            // A number key unfolds the card instead of answering unseen.
            this.pick_and_submit_question_option(0, cx);
            assert!(!this.question_collapsed);
            assert!(this.current_question().is_some());
            assert!(this.question_selected.is_empty());
            // Moving the cursor also unfolds it.
            this.toggle_question_collapsed(cx);
            this.focus_question_option(0, 1, cx);
            assert!(!this.question_collapsed);
            // The next question always arrives unfolded.
            this.toggle_question_collapsed(cx);
            this.skip_question(cx);
            this.handle_service_event(question("second"), cx);
            assert!(!this.question_collapsed);
        });
    }

    #[gpui::test]
    fn test_multi_select_preserves_choices_notes_and_question_steps(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let question = |id: &str, multi_select| maple_agent::agent::AgentQuestion {
                id: id.into(),
                header: "Choose".into(),
                question: "Which options?".into(),
                multi_select,
                options: ["A", "B", "C"]
                    .into_iter()
                    .map(|label| maple_agent::agent::AgentQuestionOption {
                        label: label.into(),
                        description: String::new(),
                    })
                    .collect(),
                permission: None,
            };
            this.handle_service_event(
                AgentServiceEvent::Question {
                    session_id: "s1".into(),
                    request_id: "multi".into(),
                    questions: vec![question("many", true), question("one", false)],
                },
                cx,
            );
            this.toggle_question_option(0, 1, cx);
            this.toggle_question_option(0, 0, cx);
            assert_eq!(this.question_selected[&0].picked, BTreeSet::from([0, 1]));
            // Number shortcuts toggle without prematurely sending the answer.
            this.pick_and_submit_question_option(0, cx);
            assert_eq!(this.question_step, 0);
            assert!(this.question_step_answers.is_empty());
            assert_eq!(this.question_selected[&0].picked, BTreeSet::from([1]));
            // Moving the Vim cursor must not check the options it passes.
            this.focus_question_option(0, 2, cx);
            this.focus_question_option(0, 0, cx);
            assert_eq!(this.question_selected[&0].picked, BTreeSet::from([1]));
            this.pick_and_submit_question_option(0, cx);
            this.pending_question_input
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("  on Linux  ", cx));
            this.submit_question(cx);
            assert_eq!(this.question_step, 1);
            assert!(this.question_selected.is_empty());
            assert_eq!(
                this.question_step_answers[&0],
                ["A", "B", "Additional note: on Linux"]
            );
            this.select_question_option(1, 0, cx);
            this.select_question_option(1, 2, cx);
            let answer: serde_json::Value =
                serde_json::from_str(&this.composed_question_answer(cx)).unwrap();
            assert_eq!(
                answer["answers"]["many"]["answers"],
                serde_json::json!(["A", "B", "Additional note: on Linux"])
            );
            assert_eq!(
                answer["answers"]["one"]["answers"],
                serde_json::json!(["C"])
            );
        });
    }

    /// Run this ignored fixture alone on a private Linux desktop. It mounts
    /// the real chat screen without credentials or a live inference request.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "interactive native question-card fixture; requires a private display"]
    fn native_question_card_fixture() {
        gpui_platform::application()
            .with_assets(crate::assets::Assets)
            .run(|cx| {
                cx.text_system()
                    .add_fonts(
                        crate::assets::FONTS
                            .iter()
                            .map(|font| std::borrow::Cow::Borrowed(*font))
                            .collect(),
                    )
                    .unwrap();
                let _shortcuts =
                    crate::shortcuts::ShortcutRuntime::bootstrap(&Default::default(), cx);
                theme::apply_preference(
                    theme::Preference::parse(&crate::settings::load_settings().theme),
                    cx,
                );
                let backend = Arc::new(
                    AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap(),
                );
                cx.open_window(
                    gpui::WindowOptions {
                        window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds::centered(
                            None,
                            gpui::size(px(1100.), px(800.)),
                            cx,
                        ))),
                        titlebar: Some(gpui::TitlebarOptions {
                            title: Some("Question card fixture".into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    |window, cx| {
                        theme::resolve(window.appearance());
                        cx.new(|cx| {
                            let mut chat =
                                ChatScreen::new_mounted(backend, "fixture-user".into(), cx);
                            chat.booting = false;
                            chat.selected_session = Some("s1".into());
                            chat.replace_timeline(vec![user_item(
                                "prompt",
                                "Choose which checks to run.",
                            )]);
                            chat.handle_service_event(
                                AgentServiceEvent::Question {
                                    session_id: "s1".into(),
                                    request_id: "fixture".into(),
                                    questions: [true, false]
                                        .into_iter()
                                        .enumerate()
                                        .map(|(index, multi_select)| {
                                            maple_agent::agent::AgentQuestion {
                                                id: format!("q{index}"),
                                                header: "Validation".into(),
                                                multi_select,
                                                question: if multi_select {
                                                    "Which checks should run?"
                                                } else {
                                                    "Which check should run first?"
                                                }
                                                .into(),
                                                options: [
                                                    "Unit tests",
                                                    "Integration tests",
                                                    "Native UI checks",
                                                ]
                                                .into_iter()
                                                .map(|label| {
                                                    maple_agent::agent::AgentQuestionOption {
                                                        label: label.into(),
                                                        description: String::new(),
                                                    }
                                                })
                                                .collect(),
                                                permission: None,
                                            }
                                        })
                                        .collect(),
                                },
                                cx,
                            );
                            chat
                        })
                    },
                )
                .unwrap();
                cx.on_window_closed(|cx, _| {
                    if cx.windows().is_empty() {
                        cx.quit();
                    }
                })
                .detach();
                cx.activate(true);
            });
    }

    #[gpui::test]
    fn test_question_typed_text_rides_along_with_picked_option(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: "q3".to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: "pick".to_string(),
                header: "Pick".to_string(),
                question: "Pick one".to_string(),
                options: vec![maple_agent::agent::AgentQuestionOption {
                    label: "A".to_string(),
                    description: "First".to_string(),
                }],
                permission: None,
            }],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            this.select_question_option(0, 0, cx);
            let input = this.pending_question_input.clone().expect("input exists");
            input.update(cx, |input, cx| input.set_text("  but only on Linux  ", cx));
            let answer = this.composed_question_answer(cx);
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            let answers = parsed["answers"]["pick"]["answers"].as_array().unwrap();
            assert_eq!(answers.len(), 2);
            assert_eq!(answers[0], "A");
            assert_eq!(answers[1], "Additional note: but only on Linux");
        });
    }

    #[gpui::test]
    fn test_multi_select_option_click_toggles_off(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: "q4".to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: true,
                id: "pick".to_string(),
                header: "Pick".to_string(),
                question: "Pick any".to_string(),
                options: vec![maple_agent::agent::AgentQuestionOption {
                    label: "A".to_string(),
                    description: "First".to_string(),
                }],
                permission: None,
            }],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            // Clicking the checked option again clears it; the typed text
            // then stands alone.
            this.toggle_question_option(0, 0, cx);
            assert_eq!(this.question_selected[&0].picked, BTreeSet::from([0]));
            this.toggle_question_option(0, 0, cx);
            assert!(this.question_selected.is_empty());
            assert!(this.current_question().is_some());
            let input = this.pending_question_input.clone().expect("input exists");
            input.update(cx, |input, cx| input.set_text("something else", cx));
            let answer = this.composed_question_answer(cx);
            let parsed: serde_json::Value = serde_json::from_str(&answer).unwrap();
            assert_eq!(parsed["answers"]["pick"]["answers"][0], "something else");
        });
    }

    #[gpui::test]
    fn test_single_choice_click_answers_at_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let question = |id: &str| maple_agent::agent::AgentQuestion {
            multi_select: false,
            id: id.to_string(),
            header: "Pick".to_string(),
            question: "Pick one".to_string(),
            options: ["A", "B"]
                .into_iter()
                .map(|label| maple_agent::agent::AgentQuestionOption {
                    label: label.to_string(),
                    description: String::new(),
                })
                .collect(),
            permission: None,
        };
        let event = AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: "q5".to_string(),
            questions: vec![question("first"), question("second")],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            // An option that is not there answers nothing.
            this.toggle_question_option(0, 7, cx);
            assert_eq!(this.question_step, 0);
            assert!(this.question_step_answers.is_empty());
            // One click records the answer and moves to the next question.
            this.toggle_question_option(0, 1, cx);
            assert_eq!(this.question_step, 1);
            assert_eq!(this.question_step_answers[&0], ["B"]);
            assert!(this.question_selected.is_empty());
            // Moving the keyboard selection still waits for Enter.
            this.focus_question_option(1, 0, cx);
            assert_eq!(this.question_step, 1);
            assert!(this.current_question().is_some());
            // The last click answers the whole card.
            this.toggle_question_option(1, 0, cx);
            assert!(this.current_question().is_some(), "wait for acceptance");
            this.finish_question_answer("q5".into(), None, Ok(true), cx);
            assert!(this.current_question().is_none());
        });
    }

    #[gpui::test]
    fn test_sidebar_filter_hides_non_matching_tasks_and_projects(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut a = summary("s1", "Fix login bug");
            a.project_root = "/work/alpha".to_string();
            let mut b = summary("s2", "Write docs");
            b.project_root = "/work/beta".to_string();
            let mut c = summary("s3", "Old login task");
            c.project_root = "/work/beta".to_string();
            c.state = AgentTaskState::Archived;
            this.sessions = vec![a, b, c];
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx).len(), 2);
            assert_eq!(this.archived_indices(cx), vec![2]);

            this.set_sidebar_filter("login", cx);
            // Only the matching task stays visible.
            assert_eq!(this.sidebar_active(cx), vec![0]);
            // Archived rows are searched too.
            assert_eq!(this.archived_indices(cx), vec![2]);

            // A project name matches all of its tasks.
            this.set_sidebar_filter("beta", cx);
            assert_eq!(this.sidebar_active(cx), vec![1]);

            this.set_sidebar_filter("", cx);
            assert_eq!(this.sidebar_active(cx).len(), 2);
        });
    }

    #[gpui::test]
    fn test_prompt_history_recall(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, _| {
            this.remember_prompt("first");
            this.remember_prompt("second");
            // Up from an empty composer walks back; Down returns to the draft.
            assert_eq!(this.recall_prompt("up", ""), Some("second".into()));
            assert_eq!(this.recall_prompt("up", "second"), Some("first".into()));
            assert_eq!(this.recall_prompt("up", "first"), None);
            assert_eq!(this.recall_prompt("down", "first"), Some("second".into()));
            assert_eq!(this.recall_prompt("down", "second"), Some(String::new()));
            // Typed text that is not a recalled prompt keeps the caret keys.
            assert_eq!(this.recall_prompt("up", "typing"), None);
            // Re-sending an old prompt moves it to the end.
            this.remember_prompt("first");
            assert_eq!(this.recall_prompt("up", ""), Some("first".into()));
        });
    }

    #[gpui::test]
    fn test_skip_question_clears_card(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = one_question("skip", "Skip me");
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            assert!(!this.pending_questions.is_empty());
            assert_eq!(
                this.sidebar.read(cx).session_activity("s1"),
                Some(SessionActivity::NeedsYou)
            );
            this.skip_question(cx);
            assert!(this.pending_questions.is_empty());
            assert!(this.question_selected.is_empty());
            assert_eq!(this.sidebar.read(cx).session_activity("s1"), None);
        });
    }

    #[gpui::test]
    fn same_task_reload_preserves_an_observed_started_wait(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.replace_timeline(vec![
                user_item("old-user", "old request"),
                file_tool(
                    "edit",
                    serde_json::json!({
                        "path": "old",
                        "edits": [{"oldText": "", "newText": "old"}]
                    }),
                ),
                AgentTimelineItem {
                    role: Some("assistant".into()),
                    ..item("old-reply", "message", Some("finished"))
                },
            ]);
            this.handle_run_event(
                "s1",
                "new-run",
                maple_agent::agent::AgentRunEvent::Started,
                cx,
            );
            assert!(this.awaiting_first_token);

            // The reload has not caught up with the run's canonical user
            // row yet. Losing timing must not resurrect the previous turn.
            this.replace_timeline(Vec::new());
            assert!(this.awaiting_first_token);
            assert!(this.waiting_slot_shown());
            this.replace_timeline(vec![user_item("new-user", "new request")]);
            assert!(this.awaiting_first_token);
            assert!(this.waiting_slot_shown());
            assert!(this.run_clocks.is_empty());
        });
    }

    #[gpui::test]
    fn external_started_and_recovery_clocks_never_claim_a_previous_turn(cx: &mut TestAppContext) {
        use std::time::Duration;

        let line = |chat: &ChatScreen| {
            let lead = chat
                .turns
                .turn_of(chat.timeline.len() - 1)
                .expect("a file call must have a turn");
            chat.turn_line(lead, false)
        };
        let worked = |chat: &ChatScreen| match line(chat) {
            turn::Line::Live { worked, .. } | turn::Line::Done { worked } => worked,
        };
        struct UiClock;
        impl Drop for UiClock {
            fn drop(&mut self) {
                motion::set_test_now(None);
            }
        }
        let _clock = UiClock;
        let began = motion::now();
        motion::set_test_now(Some(began));

        cx.executor().allow_parking();
        let screen = screen(cx);
        let mut old_edit = file_tool(
            "edit",
            serde_json::json!({
                "path": "old",
                "edits": [{"oldText": "", "newText": "old"}]
            }),
        );
        old_edit.id = "old-edit".into();
        let mut new_edit = file_tool(
            "edit",
            serde_json::json!({
                "path": "new",
                "edits": [{"oldText": "", "newText": "new"}]
            }),
        );
        new_edit.id = "new-edit".into();
        screen.update(cx, |this, cx| {
            this.replace_timeline(vec![
                user_item("old-user", "old request"),
                old_edit,
                AgentTimelineItem {
                    role: Some("assistant".into()),
                    ..item("old-reply", "message", Some("finished"))
                },
            ]);
            this.handle_run_event(
                "s1",
                "run-2",
                maple_agent::agent::AgentRunEvent::Started,
                cx,
            );
            assert!(this.awaiting_first_token);
            assert_eq!(line(this), turn::Line::Done { worked: None });
            this.handle_run_event(
                "s1",
                "run-2",
                maple_agent::agent::AgentRunEvent::TimelineItem(user_item(
                    "new-user",
                    "new request",
                )),
                cx,
            );
            assert!(this.awaiting_first_token);
            this.handle_run_event(
                "s1",
                "run-2",
                maple_agent::agent::AgentRunEvent::TimelineItem(new_edit.clone()),
                cx,
            );
            assert!(this.turn_worked.is_empty());
        });
        motion::set_test_now(Some(began + Duration::from_secs(9)));
        screen.update(cx, |this, cx| {
            assert_eq!(worked(this), Some(Duration::from_secs(9)));
            // A task replacement is the boundary at which a missed terminal
            // event can no longer be distinguished from an in-flight edit.
            this.invalidate_turn_timing();
            assert!(this.run_clocks.is_empty());
            assert!(this.turn_worked.is_empty());
            assert_eq!(worked(this), None);
            this.replace_timeline(vec![user_item("new-user", "new request"), new_edit]);
            assert!(this.run_clocks.is_empty());
            assert!(this.turn_worked.is_empty());
            this.handle_run_event(
                "s1",
                "run-2",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert_eq!(worked(this), None);
        });
    }

    #[gpui::test]
    fn test_first_agent_item_clears_waiting_state(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.awaiting_first_token = true;
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::TimelineItem(user_item("u1", "hi")),
                cx,
            );
            // The user's own echo does not stop the waiting indicator.
            assert!(this.awaiting_first_token);
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::TimelineItem(item("t1", "thinking", None)),
                cx,
            );
            assert!(!this.awaiting_first_token);
        });
    }

    #[gpui::test]
    fn test_send_closes_chip_menus(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("s1".to_string());
            this.booting = false;
            this.popup.open(ChatPopup::Model, cx);
            this.send_text("hello".to_string(), cx);
            assert_eq!(this.popup.open_key(), None);
        });
    }

    #[gpui::test]
    fn test_multi_question_batch_steps_through(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let event = AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: "batch".to_string(),
            questions: vec![
                maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "first".to_string(),
                    header: "One".to_string(),
                    question: "First?".to_string(),
                    options: vec![maple_agent::agent::AgentQuestionOption {
                        label: "Yes".to_string(),
                        description: String::new(),
                    }],
                    permission: None,
                },
                maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "second".to_string(),
                    header: "Two".to_string(),
                    question: "Second?".to_string(),
                    options: vec![maple_agent::agent::AgentQuestionOption {
                        label: "No".to_string(),
                        description: String::new(),
                    }],
                    permission: None,
                },
            ],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(event, cx);
            assert_eq!(this.question_step, 0);
            // Answer step one: the batch stays on the card, advanced.
            this.select_question_option(0, 0, cx);
            this.submit_question(cx);
            assert_eq!(this.pending_questions.len(), 1);
            assert_eq!(this.question_step, 1);
            // Answer step two: the queue pops and both answers are recorded.
            this.select_question_option(1, 0, cx);
            this.submit_question(cx);
            this.finish_question_answer("batch".into(), None, Ok(true), cx);
            assert!(this.pending_questions.is_empty());
            assert_eq!(this.question_step, 0);
            assert!(this.question_step_answers.is_empty());
        });
    }

    #[gpui::test]
    fn test_parallel_questions_queue_and_advance(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let question = |id: &str| AgentServiceEvent::Question {
            session_id: "s1".to_string(),
            request_id: id.to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: id.to_string(),
                header: "Question".to_string(),
                question: format!("Question {id}"),
                options: Vec::new(),
                permission: None,
            }],
        };
        screen.update(cx, |this, cx| {
            this.handle_service_event(question("q1"), cx);
            this.handle_service_event(question("q2"), cx);
            this.handle_service_event(question("q3"), cx);
            // Duplicate delivery must not double-queue.
            this.handle_service_event(question("q2"), cx);
            assert_eq!(this.pending_questions.len(), 3);
            assert_eq!(this.pending_questions[0].request_id, "q1");
            assert_eq!(
                this.sidebar.read(cx).session_activity("s1"),
                Some(SessionActivity::NeedsYou)
            );
            // Answering pops the head and leaves the rest queued.
            this.answer_question("first".to_string(), cx);
            this.finish_question_answer("q1".into(), None, Ok(true), cx);
            assert_eq!(this.pending_questions.len(), 2);
            assert_eq!(this.pending_questions[0].request_id, "q2");
            // Skipping pops the head too.
            this.skip_question(cx);
            assert_eq!(this.pending_questions.len(), 1);
            assert_eq!(this.pending_questions[0].request_id, "q3");
            // Every surfaced question must have an answer input; a card
            // without one is unanswerable.
            assert!(this.pending_question_input.is_some());
            this.answer_question("third".to_string(), cx);
            this.finish_question_answer("q3".into(), None, Ok(true), cx);
            assert!(this.pending_questions.is_empty());
            assert!(this.pending_question_input.is_none());
            assert_eq!(this.sidebar.read(cx).session_activity("s1"), None);
        });
    }

    #[gpui::test]
    fn test_application_vim_enter_focuses_the_question_answer(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.application_vim_enabled = false;
            chat.set_application_vim_enabled(true, cx);
            chat.replace_timeline(vec![user_item("u1", "question")]);
            chat.handle_service_event(
                AgentServiceEvent::Question {
                    session_id: "s1".to_string(),
                    request_id: "free-form".to_string(),
                    questions: vec![maple_agent::agent::AgentQuestion {
                        multi_select: false,
                        id: "answer".to_string(),
                        header: "Question".to_string(),
                        question: "What should Maple do?".to_string(),
                        options: Vec::new(),
                        permission: None,
                    }],
                },
                cx,
            );
            chat
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        let application_focus =
            cx.update(|_window, app| chat.read(app).application_focus.clone().unwrap());
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(application_focus),
            "a fresh question starts on the application-navigation proxy"
        );

        cx.simulate_keystrokes("enter");
        let answer_focus = cx.update(|_window, app| {
            chat.read(app)
                .pending_question_input
                .clone()
                .expect("question input")
                .read(app)
                .focus_handle(app)
        });
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(answer_focus),
            "Enter must provide a keyboard route into the free-form answer"
        );
        assert_eq!(
            cx.update(|_window, app| chat.read(app).pending_questions.len()),
            1,
            "focusing the answer must not submit an empty response"
        );
    }

    #[gpui::test]
    fn test_send_blocked_while_question_pending(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.pending_questions = vec![crate::backend::PendingQuestion {
                session_id: "s1".to_string(),
                request_id: "q9".to_string(),
                questions: vec![maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "paused".to_string(),
                    header: "Question".to_string(),
                    question: "Paused?".to_string(),
                    options: Vec::new(),
                    permission: None,
                }],
            }];
            this.send_text("a stray reply".to_string(), cx);
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Answer the question above first")
            );
            assert!(this.question_focus_pending);
        });
    }

    #[test]
    fn test_slash_entries_filter_and_cap() {
        let skills: Vec<AgentSlashCommand> = ["deploy", "review", "triage"]
            .into_iter()
            .map(|name| AgentSlashCommand {
                name: name.to_string(),
                description: name.to_string(),
                input_hint: None,
            })
            .collect();
        let entries = slash_entries_for("de", &skills);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "deploy");
        assert!(slash_entries_for("zzz", &skills).is_empty());
        // Six built-ins and three skills: the list stops at eight.
        assert_eq!(slash_entries_for("", &skills).len(), 8);
    }

    #[gpui::test]
    fn test_side_question_streams_into_panel(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.btw = Some(SideQuestionPanel {
                request_id: "btw-2".to_string(),
                turns: vec![SideThreadTurn {
                    question: "why?".into(),
                    answer: String::new(),
                }],
                revision: 0,
                pending: true,
                error: None,
            });
            let event =
                |request_id: &str, event: SideQuestionEvent| AgentServiceEvent::SideQuestion {
                    session_id: "s1".to_string(),
                    request_id: request_id.to_string(),
                    event,
                };
            // A stream for a closed question changes nothing.
            assert!(
                !this.apply_service_event(
                    event("btw-1", SideQuestionEvent::Chunk("old".into())),
                    cx
                )
            );
            assert!(this.apply_service_event(
                event("btw-2", SideQuestionEvent::Chunk("Because ".into())),
                cx
            ));
            assert!(
                this.apply_service_event(
                    event("btw-2", SideQuestionEvent::Chunk("so.".into())),
                    cx
                )
            );
            assert!(this.apply_service_event(event("btw-2", SideQuestionEvent::Finished), cx));
            let btw = this.btw.as_ref().expect("panel stays open");
            assert_eq!(btw.turns[0].answer, "Because so.");
            assert_eq!(btw.revision, 2);
            assert!(!btw.pending);
            assert!(this.render_btw_card(cx).is_some());
            // A follow-up keeps the finished turn and adds the new one.
            this.booting = false;
            this.ask_side_question("s1", "and then?", cx);
            let btw = this.btw.as_ref().expect("thread continues");
            assert_eq!(btw.turns.len(), 2);
            assert_eq!(btw.turns[0].answer, "Because so.");
            assert_eq!(btw.turns[1].question, "and then?");
            assert!(btw.pending);
            assert_eq!(btw.request_id, format!("btw-{}", this.btw_sequence));
            // While the thread is open, a plain message joins it instead of
            // going to the task; a command still runs as a command.
            let live_id = this.btw.as_ref().unwrap().request_id.clone();
            assert!(this.apply_service_event(event(&live_id, SideQuestionEvent::Finished), cx));
            this.btw.as_mut().unwrap().turns[1].answer = "Then that.".into();
            this.send_text("plain follow-up".to_string(), cx);
            let btw = this.btw.as_ref().expect("thread continues");
            assert_eq!(btw.turns.len(), 3);
            assert_eq!(btw.turns[2].question, "plain follow-up");
            assert!(this.try_command(Some("s1"), "/help", cx));
            assert_eq!(this.btw.as_ref().unwrap().turns.len(), 3);
            this.close_side_thread(cx);
            assert!(this.btw.is_none());
            // Esc closes the panel.
            this.btw = None;
            assert!(this.render_btw_card(cx).is_none());
            // Landing on another task by any route ends the thread.
            this.ask_side_question("s1", "again?", cx);
            assert!(this.btw.is_some());
            this.set_active_session(summary("s1", "Same"), Vec::new(), HashMap::new(), cx);
            assert!(this.btw.is_some(), "same task keeps the thread");
            this.set_active_session(summary("s2", "Other"), Vec::new(), HashMap::new(), cx);
            assert!(this.btw.is_none(), "another task ends the thread");
        });
    }

    #[gpui::test]
    fn test_builtin_commands_execute(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            assert!(this.try_command(Some("s1"), "/model", cx));
            assert!(this.popup.is_open(&ChatPopup::Model));
            // Unknown commands fall through to a normal send, as does the
            // retired `/web`.
            assert!(!this.try_command(Some("s1"), "/definitely-not-a-command", cx));
            assert!(!this.try_command(Some("s1"), "/web", cx));
            // Paths that merely start with a slash are not commands.
            assert!(!this.try_command(Some("s1"), "/etc/hosts is a path", cx));
        });
    }

    #[gpui::test]
    fn test_skill_command_resolves_via_backend(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.slash_commands = vec![AgentSlashCommand {
                name: "deploy".to_string(),
                description: "Deploy the app".to_string(),
                input_hint: None,
            }];
            assert!(this.try_command(Some("s1"), "/deploy staging", cx));
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Loading skill…")
            );
        });
    }

    fn long_tool(id: &str, status: &str) -> AgentTimelineItem {
        let mut tool = item(id, "tool", None);
        tool.title = Some("shell".to_string());
        tool.input = Some(serde_json::json!({"command": "ls"}));
        tool.status = Some(status.to_string());
        tool.output = Some(serde_json::json!({"stdout": "x".repeat(600)}));
        tool
    }

    #[gpui::test]
    fn test_tool_summary_gating(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.summaries_enabled = true;
            // A call still streaming its arguments has no input yet.
            let mut started = item("tool-1", "tool", None);
            started.status = Some("running".to_string());
            this.apply_incoming_item("s1", started, cx);
            assert!(this.summary_requests.is_empty());
            // Once the input is complete the call is summarized while it
            // runs, without waiting for its output.
            let mut running = long_tool("tool-1", "running");
            running.output = None;
            this.apply_incoming_item("s1", running, cx);
            assert!(this.summary_requests.contains("tool-1"));
            assert_eq!(this.summary_inflight.len(), 1);
            // Its completion does not ask again.
            this.apply_incoming_item("s1", long_tool("tool-1", "completed"), cx);
            assert_eq!(this.summary_inflight.len(), 1);
            // A call with no output at all is still summarized.
            let mut silent = item("tool-2", "tool", None);
            silent.status = Some("completed".to_string());
            silent.input = Some(serde_json::json!({"q": 1}));
            silent.output = Some(serde_json::json!({"stdout": "  "}));
            let index = this.apply_timeline_item("s1", silent).into_index().unwrap();
            this.maybe_summarize_tool(index, cx);
            assert!(this.summary_requests.contains("tool-2"));
            // Off in settings: nothing is asked.
            this.summaries_enabled = false;
            this.apply_incoming_item("s1", long_tool("tool-3", "running"), cx);
            assert!(!this.summary_requests.contains("tool-3"));
        });
    }

    /// A tool row as the live run streams it: occurrence `n` of run-1.
    fn live_tool(n: u64, status: &str) -> AgentTimelineItem {
        let mut tool = long_tool(&format!("tool-{n}"), status);
        if status == "running" {
            tool.output = None;
        }
        tool.live = Some(maple_agent::agent::AgentLiveRowIdentity {
            run_id: "run-1".to_string(),
            occurrence: n,
        });
        tool
    }

    /// The same row once committed, as durable row `row_seq` of task s1.
    fn durable_tool(n: u64, row_seq: i64) -> AgentTimelineItem {
        let mut tool = live_tool(n, "completed");
        tool.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
            task_id: "s1".to_string(),
            rows_epoch: 1,
            row_seq,
            update_seq: 1,
        });
        tool
    }

    fn probe_summaries(this: &mut ChatScreen) {
        this.summaries_enabled = true;
        this.summary_probe = Some(Default::default());
    }

    fn probe(this: &ChatScreen) -> &summaries::SummaryProbe {
        this.summary_probe.as_ref().unwrap()
    }

    fn answer(this: &mut ChatScreen, token: u64, label: &str, cx: &mut Context<ChatScreen>) {
        let generation = this.summary_generation;
        this.finish_summary(
            token,
            generation,
            Ok(ToolStartSummary::Label(Some(label.to_string()))),
            cx,
        );
    }

    /// No summary state is left under a live key once its row is durable.
    fn assert_no_live_keys(this: &ChatScreen) {
        assert!(
            this.tool_summaries
                .keys()
                .all(|key| !key.starts_with("live:"))
        );
        assert!(
            this.summary_requests
                .iter()
                .all(|key| !key.starts_with("live:"))
        );
        assert!(this.unsaved_summaries.is_empty());
        assert!(this.summary_queue.is_empty());
        assert!(this.summary_inflight.is_empty());
    }

    fn assert_saved_once(this: &ChatScreen, row_seq: i64, label: &str) {
        let saves = &probe(this).saves;
        assert_eq!(saves.len(), 1);
        assert_eq!(
            (
                saves[0].task.as_str(),
                saves[0].rows_epoch,
                saves[0].row_seq
            ),
            ("s1", 1, row_seq)
        );
        assert_eq!(saves[0].summary, label);
    }

    #[gpui::test]
    fn test_tool_summary_persisted_before_its_reply_lands_on_the_durable_row(
        cx: &mut TestAppContext,
    ) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.apply_incoming_item("s1", live_tool(1, "running"), cx);
            let (token, key, ask) = probe(this).requests[0].clone();
            assert_eq!(
                (key.as_str(), ask),
                ("live:run-1:1", summaries::SummaryAsk::ToolStart)
            );
            // The row commits while the model is still answering.
            this.apply_incoming_item("s1", durable_tool(1, 3), cx);
            assert_eq!(probe(this).requests.len(), 1);
            answer(this, token, "Lists the files", cx);
            assert_eq!(probe(this).requests.len(), 1);
            assert_eq!(
                this.tool_summaries.get("stored:s1:1:3").map(|s| s.as_ref()),
                Some("Lists the files")
            );
            assert_saved_once(this, 3, "Lists the files");
            assert_no_live_keys(this);
        });
    }

    #[gpui::test]
    fn test_tool_summary_reply_before_persistence_is_stored_once_durable(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.apply_incoming_item("s1", live_tool(1, "running"), cx);
            let token = probe(this).requests[0].0;
            answer(this, token, "Lists the files", cx);
            // Live-only so far: shown, not stored.
            assert!(this.tool_summaries.contains_key("live:run-1:1"));
            assert!(probe(this).saves.is_empty());
            this.apply_incoming_item("s1", durable_tool(1, 3), cx);
            assert_eq!(probe(this).requests.len(), 1);
            assert_eq!(
                this.tool_summaries.get("stored:s1:1:3").map(|s| s.as_ref()),
                Some("Lists the files")
            );
            assert_saved_once(this, 3, "Lists the files");
            assert_no_live_keys(this);
        });
    }

    #[gpui::test]
    fn test_queued_tool_summary_follows_its_row_when_it_becomes_durable(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            for n in 1..=4 {
                this.apply_incoming_item("s1", live_tool(n, "running"), cx);
            }
            // Three ride; the fourth waits for a slot.
            assert_eq!(probe(this).requests.len(), 3);
            assert_eq!(this.summary_queue.len(), 1);
            this.apply_incoming_item("s1", durable_tool(4, 9), cx);
            assert_eq!(probe(this).requests.len(), 3);
            for token in [0, 1, 2] {
                answer(this, token, &format!("Call {token}"), cx);
            }
            // The freed slot asks for the row under its durable key.
            assert_eq!(probe(this).requests.len(), 4);
            let (token, key, _) = probe(this).requests[3].clone();
            assert_eq!(key, "stored:s1:1:9");
            answer(this, token, "Fourth call", cx);
            assert_eq!(probe(this).requests.len(), 4);
            assert_eq!(
                this.tool_summaries.get("stored:s1:1:9").map(|s| s.as_ref()),
                Some("Fourth call")
            );
            assert!(!this.tool_summaries.contains_key("live:run-1:4"));
            // Only the durable row is stored; the others are still live.
            assert_saved_once(this, 9, "Fourth call");
            assert_eq!(this.unsaved_summaries.len(), 3);
        });
    }

    #[gpui::test]
    fn test_host_without_input_summaries_summarizes_that_call_from_its_output(
        cx: &mut TestAppContext,
    ) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.apply_incoming_item("s1", live_tool(1, "running"), cx);
            let generation = this.summary_generation;
            this.finish_summary(0, generation, Ok(ToolStartSummary::NeedsOutput), cx);
            // That call waits for its output; the next call checks support
            // again instead of remembering the host as unsupported.
            this.apply_incoming_item("s1", live_tool(2, "running"), cx);
            assert_eq!(probe(this).requests.len(), 2);
            assert_eq!(probe(this).requests[1].2, summaries::SummaryAsk::ToolStart);
            // The waiting row commits, then completes: it is asked once, with
            // its output, under its durable key.
            this.apply_incoming_item("s1", durable_tool(1, 3), cx);
            let (token, key, ask) = probe(this).requests[2].clone();
            assert_eq!(key, "stored:s1:1:3");
            assert!(
                matches!(ask, summaries::SummaryAsk::ToolOutput(output) if output.contains("xxx"))
            );
            answer(this, token, "Listed the files", cx);
            this.apply_incoming_item("s1", durable_tool(1, 3), cx);
            assert_eq!(probe(this).requests.len(), 3);
            assert_saved_once(this, 3, "Listed the files");
            assert!(
                this.output_summaries
                    .iter()
                    .all(|key| !key.starts_with("live:"))
            );
        });
    }

    const DURABLE_THINKING_ID: &str = "stored:s1:1:5";

    fn durable_thinking(id: &str, text: &str) -> AgentTimelineItem {
        let mut thought = item(id, "thinking", Some(text));
        thought.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
            task_id: "s1".to_string(),
            rows_epoch: 1,
            row_seq: 5,
            update_seq: 1,
        });
        thought
    }

    #[gpui::test]
    fn test_streaming_thinking_summary_runs_once_then_finalizes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.apply_incoming_item(
                "s1",
                durable_thinking("th-1", &"思".repeat(299)),
                cx,
            );
            assert!(probe(this).requests.is_empty());

            this.apply_incoming_item(
                "s1",
                durable_thinking("th-1", &"思".repeat(300)),
                cx,
            );
            assert_eq!(probe(this).requests.len(), 1);
            assert!(
                matches!(&probe(this).requests[0].2, summaries::SummaryAsk::Thinking(text) if text.chars().count() == 300)
            );
            let token = probe(this).requests[0].0;
            assert!(this.thinking_inflight[&token].provisional);

            // More streaming text does not refresh the early summary.
            this.apply_incoming_item(
                "s1",
                durable_thinking("th-1", &"思".repeat(900)),
                cx,
            );
            assert_eq!(probe(this).requests.len(), 1);
            assert!(this.is_run_active());
            assert_eq!(this.timeline.len(), 1);
            assert_eq!(
                this.thinking_inflight[&token]
                .source_text
                .as_deref()
                .map_or(0, |text| text.chars().count()),
                300
            );
            assert_eq!(
                this.timeline[0].text.as_deref().map(|text| text.chars().count()),
                Some(900)
            );
            answer(this, token, "Early plan", cx);
            assert!(this.provisional_summaries.contains(DURABLE_THINKING_ID));
            assert!(probe(this).saves.is_empty());
            assert!(!this.summary_requests.contains(DURABLE_THINKING_ID));

            // A following item finalizes the thought and upgrades its label.
            this.apply_incoming_item("s1", item("m-1", "message", Some("done")), cx);
            assert_eq!(probe(this).requests.len(), 2);
            assert!(
                matches!(&probe(this).requests[1].2, summaries::SummaryAsk::Thinking(text) if text.chars().count() == 900)
            );
            let final_token = probe(this).requests[1].0;
            assert!(!this.thinking_inflight[&final_token].provisional);
            answer(this, final_token, "Final decision", cx);
            assert!(!this.provisional_summaries.contains(DURABLE_THINKING_ID));
            assert_eq!(
                this.tool_summaries
                    .get(DURABLE_THINKING_ID)
                    .map(|s| s.as_ref()),
                Some("Final decision")
            );
            assert_saved_once(this, 5, "Final decision");
        });
    }

    #[gpui::test]
    fn test_unchanged_streaming_snapshot_promotes_to_final(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.apply_incoming_item("s1", durable_thinking("th-1", &"p".repeat(300)), cx);
            assert_eq!(probe(this).requests.len(), 1);
            let token = probe(this).requests[0].0;

            this.active_runs.clear();
            this.maybe_summarize_thinking(0, cx);
            assert_eq!(probe(this).requests.len(), 1);
            answer(this, token, "Completed thought", cx);

            assert_eq!(probe(this).requests.len(), 1);
            assert!(!this.provisional_summaries.contains(DURABLE_THINKING_ID));
            assert_saved_once(this, 5, "Completed thought");
        });
    }

    #[gpui::test]
    fn test_stored_final_summary_replaces_early_without_another_request(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.apply_incoming_item("s1", durable_thinking("th-1", &"p".repeat(300)), cx);
            let token = probe(this).requests[0].0;
            answer(this, token, "Early plan", cx);
            assert!(this.provisional_summaries.contains(DURABLE_THINKING_ID));
            this.active_runs.clear();

            let stored = HashMap::from([(
                DURABLE_THINKING_ID.to_string(),
                SharedString::from("Stored final"),
            )]);
            this.set_active_session(
                summary("s1", "A"),
                vec![durable_thinking("th-1", &"p".repeat(300))],
                stored,
                cx,
            );

            assert!(!this.provisional_summaries.contains(DURABLE_THINKING_ID));
            assert_eq!(
                this.tool_summaries
                    .get(DURABLE_THINKING_ID)
                    .map(|text| text.as_ref()),
                Some("Stored final")
            );
            assert_eq!(probe(this).requests.len(), 1);
            assert!(probe(this).saves.is_empty());
        });
    }

    #[gpui::test]
    fn test_early_response_cannot_replace_a_stored_final_summary(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.apply_incoming_item("s1", durable_thinking("th-1", &"p".repeat(300)), cx);
            let token = probe(this).requests[0].0;

            // Another surface persists its final answer while our early one
            // is still in flight. The late early response must be ignored.
            this.merge_stored_summaries(std::iter::once((
                DURABLE_THINKING_ID.to_string(),
                SharedString::from("Stored final"),
            )));
            this.active_runs.clear();
            answer(this, token, "Stale early", cx);

            assert_eq!(
                this.tool_summaries
                    .get(DURABLE_THINKING_ID)
                    .map(|text| text.as_ref()),
                Some("Stored final")
            );
            assert!(!this.provisional_summaries.contains(DURABLE_THINKING_ID));
            assert!(!this.summary_requests.contains(DURABLE_THINKING_ID));
            assert_eq!(probe(this).requests.len(), 1);
            assert!(probe(this).saves.is_empty());
        });
    }

    #[gpui::test]
    fn test_queued_early_thinking_becomes_final_when_it_starts(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            for n in 1..=3 {
                this.apply_incoming_item("s1", live_tool(n, "running"), cx);
            }
            this.apply_incoming_item("s1", durable_thinking("th-1", &"p".repeat(300)), cx);
            assert_eq!(this.summary_inflight.len(), 3);
            assert_eq!(this.summary_queue.len(), 1);
            assert_eq!(probe(this).requests.len(), 3);

            this.active_runs.clear();
            answer(this, 0, "First tool", cx);
            assert_eq!(probe(this).requests.len(), 4);
            let queued_token = probe(this).requests[3].0;
            assert_eq!(queued_token, 3);
            assert!(!this.thinking_inflight[&queued_token].provisional);
            assert!(
                matches!(&probe(this).requests[3].2, summaries::SummaryAsk::Thinking(text) if text.chars().count() == 300)
            );
        });
    }

    #[gpui::test]
    fn test_streaming_thinking_failure_does_not_start_a_refresh_loop(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.apply_incoming_item("s1", durable_thinking("th-1", &"x".repeat(300)), cx);
            let generation = this.summary_generation;
            this.finish_summary(0, generation, Err("offline".to_string()), cx);
            this.apply_incoming_item("s1", durable_thinking("th-1", &"x".repeat(1200)), cx);
            assert_eq!(probe(this).requests.len(), 1);

            this.active_runs.clear();
            this.maybe_summarize_thinking(0, cx);
            assert_eq!(probe(this).requests.len(), 2);
            assert!(!this.thinking_inflight[&1].provisional);
        });
    }

    #[gpui::test]
    fn test_final_thinking_threshold_counts_unicode_characters(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            probe_summaries(this);
            this.apply_incoming_item("s1", durable_thinking("th-1", &"思".repeat(199)), cx);
            assert!(probe(this).requests.is_empty());
            this.apply_incoming_item("s1", durable_thinking("th-1", &"思".repeat(200)), cx);
            assert_eq!(probe(this).requests.len(), 1);
            assert!(!this.thinking_inflight[&0].provisional);
        });
    }

    #[gpui::test]
    fn test_tool_summaries_queue_past_the_slot_cap(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.summaries_enabled = true;
            for n in 0..5 {
                let index = this
                    .apply_timeline_item("s1", long_tool(&format!("t{n}"), "completed"))
                    .into_index()
                    .unwrap();
                this.maybe_summarize_tool(index, cx);
            }
            // Three ride at once; the rest wait instead of being dropped.
            assert_eq!(this.summary_inflight.len(), 3);
            assert_eq!(this.summary_queue.len(), 2);
            assert_eq!(this.summary_requests.len(), 5);
            // A session switch restarts the slots and drops the queue.
            let before = this.summary_generation;
            this.set_active_session(summary("s2", "B"), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.summary_generation, before + 1);
            assert!(this.summary_inflight.is_empty());
            assert!(this.summary_queue.is_empty());
            assert!(this.summary_requests.is_empty());
        });
    }

    #[gpui::test]
    fn test_finished_run_drops_its_questions(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.handle_service_event(one_question("q", "Still there?"), cx);
            this.select_question_option(0, 0, cx);
            assert!(this.current_question().is_some());
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Cancelled,
                ),
                cx,
            );
            assert!(this.pending_questions.is_empty());
            assert!(this.pending_question_input.is_none());
            assert!(this.question_selected.is_empty());
            assert_eq!(this.question_step, 0);
            // The composer is unblocked again.
            this.booting = false;
            this.send_text("next".to_string(), cx);
            assert_ne!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Answer the question above first")
            );
        });
    }

    #[gpui::test]
    fn test_questions_are_scoped_to_their_session(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let other = AgentServiceEvent::Question {
            session_id: "s2".to_string(),
            request_id: "req-other".to_string(),
            questions: vec![maple_agent::agent::AgentQuestion {
                multi_select: false,
                id: "other".to_string(),
                header: "Question".to_string(),
                question: "From another task".to_string(),
                options: Vec::new(),
                permission: None,
            }],
        };
        screen.update(cx, |this, cx| {
            this.active_runs
                .insert("s2".to_string(), "run-2".to_string());
            this.handle_service_event(other, cx);
            // Queued for later, but not shown and not blocking this task.
            assert_eq!(this.pending_questions.len(), 1);
            assert!(this.current_question().is_none());
            assert!(this.pending_question_input.is_none());
            this.booting = false;
            this.send_text("still typing here".to_string(), cx);
            assert_ne!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Answer the question above first")
            );
            // Escape must not cancel the other session's run.
            this.skip_question(cx);
            assert_eq!(this.pending_questions.len(), 1);
            // A second question for the shown session keeps the pick made
            // on the first card.
            let mut event = one_question("a", "First?");
            if let AgentServiceEvent::Question { questions, .. } = &mut event {
                questions[0]
                    .options
                    .push(maple_agent::agent::AgentQuestionOption {
                        label: "A".into(),
                        description: String::new(),
                    });
            }
            this.handle_service_event(event, cx);
            this.select_question_option(0, 0, cx);
            this.handle_service_event(one_question("b", "Second?"), cx);
            assert_eq!(this.question_selected[&0].picked, BTreeSet::from([0]));
            // Switching to the other task shows its card.
            this.set_active_session(summary("s2", "B"), Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.current_question().map(|q| q.request_id.as_str()),
                Some("req-other")
            );
            assert!(this.pending_question_input.is_some());
            assert!(this.question_selected.is_empty());
            // Switching back still shows the first task's card.
            this.set_active_session(summary("s1", "A"), Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.current_question().map(|q| q.request_id.as_str()),
                Some("req-a")
            );
        });
    }

    #[gpui::test]
    fn test_project_selection_rejects_reentry_and_relative_paths(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.root_selecting = true;
            this.select_project_root(absolute_fixture_root("other"), cx);
            assert!(this.root_selecting);
            this.root_selecting = false;
            this.select_project_root("relative".to_string(), cx);
            assert!(!this.root_selecting);
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Enter an absolute directory path")
            );
        });
    }

    /// A project selection moves the navigation generation only when it
    /// lands, so a registration that fails leaves loads in flight alive,
    /// while a task clicked meanwhile supersedes the selection callback.
    #[gpui::test]
    fn test_project_selection_keeps_loads_alive_until_it_lands(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let old_selection = this.selection_generation;
            let old_reload = this.reload_generation;
            this.select_project_root(absolute_fixture_root("other"), cx);

            assert!(this.root_selecting);
            assert_eq!(this.selection_generation, old_selection);
            assert_eq!(this.reload_generation, old_reload);

            this.select_session("newer-task", cx);
            assert!(this.selection_generation > old_selection);
        });
    }

    /// A session list requested before a click must not auto-select over
    /// the click, whose load leaves the selection empty until it lands.
    #[gpui::test]
    fn test_session_list_does_not_auto_select_over_a_newer_click(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.selected_session = None;
            let requested = this.selection_generation;
            this.select_session("clicked", cx);

            this.apply_session_list(vec![summary_at("s1", "A", "/work/alpha")], requested, cx);

            assert_eq!(this.selected_session, None);
            assert!(!this.session_setup_pending);
            assert_eq!(this.sessions.len(), 1);
        });
    }

    /// While a project selection is landing, neither "New Task" nor a
    /// first send may run ahead of it.
    #[gpui::test]
    fn test_new_task_waits_for_a_project_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.root_selecting = true;
            let generation = this.selection_generation;
            this.new_session(cx);
            assert!(!this.session_setup_pending);
            assert_eq!(this.selection_generation, generation);
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert!(this.notice.is_some());

            this.booting = false;
            this.selected_session = None;
            this.send_text("hello".to_string(), cx);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
        });
    }

    /// "New Task" clears the selection and shows the empty screen for the
    /// visible project; no task is created until something is sent.
    #[gpui::test]
    fn test_new_task_clears_the_selection_and_creates_nothing(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.sessions = vec![summary_at("s1", "Hello", "/work/alpha")];
            this.selected_session = Some("s1".to_string());
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.loading_session = Some("s1".to_string());
            let generation = this.selection_generation;

            this.new_session(cx);

            assert_eq!(this.selected_session, None);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert!(this.timeline.is_empty());
            assert_eq!(this.loading_session, None);
            assert_eq!(this.project_root.as_deref(), Some("/work/alpha"));
            assert!(
                this.selection_generation > generation,
                "a draft is navigation"
            );
            assert_eq!(this.sessions.len(), 1, "no row was added");
        });
    }

    /// Opening a task points the selector at the model it last used without
    /// changing the account default. Its menu offers every model, and a pick
    /// there is the task's alone; only a pick on New Task becomes the
    /// account default.
    #[gpui::test]
    fn test_existing_task_opens_on_its_model_and_offers_every_model(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/tmp/proj".to_string());
            this.models = vec!["glm-5-3".into(), "kimi-k3".into()];
            this.default_model = Some("glm-5-3".into());
            this.selected_model = Some("glm-5-3".into());

            this.model_labels.insert("kimi-k3".into(), "Kimi K3".into());
            assert_eq!(this.model_label("kimi-k3"), "Kimi K3");
            assert_eq!(this.model_label("unknown-model"), "unknown-model");

            let mut glm = summary("glm-task", "GLM");
            glm.model = Some("glm-5-3".into());
            glm.message_count = 2;
            let mut kimi = summary("kimi-task", "Kimi");
            kimi.model = Some("kimi-k3".into());
            kimi.message_count = 3;

            this.set_active_session(kimi.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));
            assert_eq!(this.default_model.as_deref(), Some("glm-5-3"));

            this.pick_model("glm-5-3".into(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("glm-5-3"));
            assert_eq!(this.default_model.as_deref(), Some("glm-5-3"));
            assert!(this.notice.is_none());

            // Reopened before a message, the task is still on its own model.
            this.set_active_session(glm.clone(), Vec::new(), HashMap::new(), cx);
            this.set_active_session(kimi, Vec::new(), HashMap::new(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));

            this.set_active_session(glm, Vec::new(), HashMap::new(), cx);
            this.pick_model("kimi-k3".into(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));
            assert_eq!(this.default_model.as_deref(), Some("glm-5-3"));

            this.new_session(cx);
            assert_eq!(this.selected_model.as_deref(), Some("glm-5-3"));
            this.pick_model("kimi-k3".into(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));
            assert_eq!(this.default_model.as_deref(), Some("kimi-k3"));
        });
    }

    /// A pick waits for the task's next message: updates of the task on its
    /// old model leave it alone, and a switch the task makes, here or on
    /// another surface, moves the selector to the new model.
    #[gpui::test]
    fn test_a_pick_waits_for_the_next_message_and_switches_follow(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::AgentRunEvent;
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/tmp/proj".to_string());
            this.models = vec!["glm-5-3".into(), "kimi-k3".into()];
            this.default_model = Some("glm-5-3".into());
            this.selected_model = Some("glm-5-3".into());

            let mut created = summary("new-task", "New");
            created.model = Some("glm-5-3".into());
            created.message_count = 0;
            this.upsert_session(created.clone(), cx);
            this.set_active_session(created.clone(), Vec::new(), HashMap::new(), cx);

            let mut sent = created;
            sent.message_count = 2;
            this.handle_run_event(
                "new-task",
                "r1",
                AgentRunEvent::SessionUpdated(sent.clone()),
                cx,
            );
            assert_eq!(this.selected_model.as_deref(), Some("glm-5-3"));

            this.pick_model("kimi-k3".into(), cx);
            sent.updated_ms += 1;
            this.handle_run_event(
                "new-task",
                "r1",
                AgentRunEvent::SessionUpdated(sent.clone()),
                cx,
            );
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));

            let mut switched = sent.clone();
            switched.model = Some("kimi-k3".into());
            this.handle_run_event(
                "new-task",
                "r2",
                AgentRunEvent::SessionUpdated(switched.clone()),
                cx,
            );
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));

            // Another surface runs the task on GLM again.
            let mut elsewhere = switched;
            elsewhere.model = Some("glm-5-3".into());
            this.upsert_session(elsewhere, cx);
            assert_eq!(this.selected_model.as_deref(), Some("glm-5-3"));
            assert_eq!(this.default_model.as_deref(), Some("glm-5-3"));
        });
    }

    /// Deleting the last task of a project leaves an empty screen that uses
    /// the default model, not the deleted task's model.
    #[gpui::test]
    fn test_leaving_a_task_restores_the_default_model(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/tmp/proj".to_string());
            this.models = vec!["glm-5-3".into(), "kimi-k3".into()];
            this.default_model = Some("glm-5-3".into());
            this.selected_model = Some("glm-5-3".into());

            let mut kimi = summary("kimi-task", "Kimi");
            kimi.model = Some("kimi-k3".into());
            kimi.message_count = 3;
            this.sessions = vec![kimi.clone()];
            this.set_active_session(kimi, Vec::new(), HashMap::new(), cx);
            assert_eq!(this.selected_model.as_deref(), Some("kimi-k3"));

            this.remove_session("kimi-task", cx);
            assert!(this.selected_session.is_none());
            assert_eq!(this.selected_model.as_deref(), Some("glm-5-3"));
            let request = this.new_session_request().expect("request");
            assert_eq!(request.model.as_deref(), Some("glm-5-3"));
        });
    }

    #[gpui::test]
    fn missing_project_does_not_implicitly_create_a_scratch_folder(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            this.new_session(cx);
            this.set_project_context(None, cx);
            this.send_text("A draft without a project".into(), cx);
            assert!(!this.scratch_project);
            assert!(this.scratch_creation.is_none());
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert!(this.new_session_request().is_none());
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Choose a project before creating a task")
            );
        });
    }

    #[gpui::test]
    fn scratch_selection_is_only_intent_and_first_send_creates_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            this.new_session(cx);
            this.selected_model = Some("chosen-model".into());
            this.select_scratch_project(cx);
            assert!(this.scratch_project);
            assert_eq!(this.project_root, None);
            assert_eq!(this.project_label(cx), "New project");
            assert_eq!(this.selected_model.as_deref(), Some("chosen-model"));
            assert!(!this.session_setup_pending);
            assert!(this.scratch_creation.is_none());
            assert!(this.pending_first_send.is_none());
            assert!(this.screen_focus_pending);
            assert!(this.new_session_request().is_none());

            this.send_text("Make a timer".into(), cx);
            let generation = this.selection_generation;
            assert_eq!(this.scratch_creation, Some(generation));
            assert!(this.session_setup_pending);
            this.send_text("duplicate".into(), cx);
            assert_eq!(
                this.pending_first_send.as_ref().unwrap().text(),
                "Make a timer"
            );
            this.finish_scratch_project(
                generation,
                this.host_recovery.epoch,
                &this.user_id.clone(),
                Ok(crate::backend::SelectedProject {
                    project_root: absolute_fixture_root("scratch"),
                    project: recent_root(&absolute_fixture_root("scratch")),
                }),
                cx,
            );
            assert!(!this.scratch_project);
            assert_eq!(this.project_root, Some(absolute_fixture_root("scratch")));
            assert!(this.scratch_creation.is_none());
            assert!(
                this.session_setup_pending,
                "the existing session pipeline takes over"
            );
            assert_eq!(
                this.new_session_request().unwrap().model.as_deref(),
                Some("chosen-model")
            );
            assert_eq!(
                this.pending_first_send.as_ref().unwrap().text(),
                "Make a timer"
            );
        });
    }

    #[gpui::test]
    fn scratch_failure_keeps_intent_and_never_uses_previous_project(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            this.project_root = Some(absolute_fixture_root("previous"));
            this.select_scratch_project(cx);
            this.send_text("Make a timer".into(), cx);
            this.finish_scratch_project(
                this.selection_generation,
                this.host_recovery.epoch,
                &this.user_id.clone(),
                Err("Cannot create folder".into()),
                cx,
            );
            assert!(this.scratch_project);
            assert!(this.project_root.is_none());
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert!(this.selected_session.is_none());
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Cannot create folder")
            );
            this.send_text("Make a timer".into(), cx);
            assert!(
                this.scratch_creation.is_some(),
                "an explicit retry can create"
            );
        });
    }

    #[gpui::test]
    fn late_scratch_result_cannot_send_after_navigation_account_or_host_change(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        for change in 0..4 {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.booting = false;
                this.select_scratch_project(cx);
                this.send_text("Do not send later".into(), cx);
                let generation = this.selection_generation;
                let epoch = this.host_recovery.epoch;
                let owner = this.user_id.clone();
                match change {
                    0 => this.begin_navigation(),
                    1 => this.host_recovery.epoch += 1,
                    2 => this.user_id = "another-account".into(),
                    _ => this.cancel_scratch_send(cx),
                }
                this.finish_scratch_project(
                    generation,
                    epoch,
                    &owner,
                    Ok(crate::backend::SelectedProject {
                        project_root: absolute_fixture_root("late"),
                        project: recent_root(&absolute_fixture_root("late")),
                    }),
                    cx,
                );
                assert!(this.selected_session.is_none());
                assert!(this.project_root.is_none());
                assert!(this.pending_first_send.is_none());
                assert!(!this.session_setup_pending);
                assert!(!this.awaiting_first_token);
            });
        }
    }

    /// Settings and the plan gate hide the chat on the same computer; that
    /// is not a switch, so the folder result still sends the first message.
    #[gpui::test]
    fn hiding_the_chat_keeps_a_pending_scratch_send(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            this.select_scratch_project(cx);
            this.send_text("Send after settings".into(), cx);
            let generation = this.selection_generation;
            this.set_visible(false, cx);
            assert_eq!(this.scratch_creation, Some(generation));
            assert_eq!(this.selection_generation, generation);
            assert_eq!(
                this.pending_first_send.as_ref().unwrap().text(),
                "Send after settings"
            );
            assert!(this.notice.is_none());
            this.set_visible(true, cx);
            this.finish_scratch_project(
                generation,
                this.host_recovery.epoch,
                &this.user_id.clone(),
                Ok(crate::backend::SelectedProject {
                    project_root: absolute_fixture_root("scratch"),
                    project: recent_root(&absolute_fixture_root("scratch")),
                }),
                cx,
            );
            assert_eq!(this.project_root, Some(absolute_fixture_root("scratch")));
            assert_eq!(
                this.pending_first_send.as_ref().unwrap().text(),
                "Send after settings"
            );
            assert!(this.session_setup_pending);
        });
    }

    /// The first send on the empty screen creates the task, carrying the
    /// draft's mode and model, and sends once the task lands.
    #[gpui::test]
    fn test_first_send_creates_the_task_then_sends(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.selected_model = Some("model-x".to_string());
            this.default_model = Some("model-x".to_string());
            let request = this.new_session_request().expect("draft request");
            assert_eq!(request.model.as_deref(), Some("model-x"));
            assert_eq!(request.mcp_server_names, None);
            let generation = this.selection_generation;

            this.send_text("hello".to_string(), cx);

            assert!(this.session_setup_pending);
            assert_eq!(
                this.pending_first_send,
                Some(FirstSend::Message {
                    text: "hello".to_string(),
                    steer: false,
                })
            );
            assert_eq!(
                this.selected_session, None,
                "nothing is selected until the task lands"
            );

            // The create lands: the task is selected and the message goes
            // out to it.
            this.finish_new_session(
                summary_at("created", "New Task", "/work/alpha"),
                generation,
                cx,
            );
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert!(this.awaiting_first_token, "the send was dispatched");
        });
    }

    /// A newly created task waits for its subscription, and a later
    /// navigation wins even while that acknowledgement is in flight.
    #[gpui::test]
    fn new_task_waits_for_subscription_and_yields_to_newer_navigation(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            this.session_setup_pending = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "first message".into(),
                steer: false,
            });
            let generation = this.selection_generation;
            let intent = this.backend.next_subscription_intent();
            let epoch = this.host_recovery.epoch;
            this.subscribe_new_session(
                summary_at("created", "New Task", &root),
                generation,
                intent,
                epoch,
                cx,
            );
            assert!(this.session_setup_pending);
            assert!(this.pending_first_send.is_some());
            assert!(this.selected_session.is_none());
            assert!(
                !this.awaiting_first_token,
                "no send before subscription acknowledgement"
            );

            // Navigation during the subscription round trip supersedes the
            // first send just as navigation during task creation does.
            this.begin_navigation();
            this.withdraw_first_send(cx);
            this.set_active_session(
                summary_at("newer", "Newer selection", &root),
                Vec::new(),
                HashMap::new(),
                cx,
            );
        });
        wait_until(&chat, cx, "old subscription callback settled", |this| {
            !this.session_setup_pending
        });
        chat.update(cx, |this, _| {
            assert_eq!(this.selected_session.as_deref(), Some("newer"));
            assert!(this.pending_first_send.is_none());
            assert!(!this.awaiting_first_token, "the abandoned task never sent");
        });
    }

    /// Enter while the first send is still creating its task does not
    /// start a second create; the new text waits in the composer.
    #[gpui::test]
    fn test_send_during_a_pending_create_does_not_start_another(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.send_text("first".to_string(), cx);
            assert!(this.session_setup_pending);

            this.send_text("second".to_string(), cx);

            assert_eq!(
                this.pending_first_send,
                Some(FirstSend::Message {
                    text: "first".to_string(),
                    steer: false,
                })
            );
            assert!(this.notice.is_some());
            // "New Task" cannot supersede the create either.
            let generation = this.selection_generation;
            this.new_session(cx);
            assert_eq!(this.selection_generation, generation);
        });
    }

    /// The created task is compared with the composer before anything is
    /// sent: a custom server switched on after Enter, and a default-on
    /// external agent explicitly switched off. With a difference the send
    /// waits for the apply; with none it goes out at once.
    #[gpui::test]
    fn test_first_send_applies_the_composer_before_sending(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.draft = true;
            this.set_draft_mcp_defaults(vec![
                draft_mcp_row(mcp_server("docs", true)),
                draft_mcp_row(mcp_server("wiki", false)),
                AgentSessionMcpServer {
                    name: "codex".to_string(),
                    kind: AgentSessionIntegrationKind::ExternalAgent,
                    display_name: "Codex".to_string(),
                    description: String::new(),
                    transport: "external_agent".to_string(),
                    enabled: true,
                    available: true,
                },
            ]);
            let request = this.new_session_request().expect("draft request");
            assert_eq!(request.mcp_server_names, Some(vec!["docs".to_string()]));
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);
            let generation = this.selection_generation;

            // While the create is in flight: wiki on, Codex off.
            this.toggle_session_mcp(
                "wiki".to_string(),
                AgentSessionIntegrationKind::Mcp,
                true,
                cx,
            );
            this.toggle_session_mcp(
                "codex".to_string(),
                AgentSessionIntegrationKind::ExternalAgent,
                false,
                cx,
            );

            // The host reports the created task's saved settings, not a
            // prediction from an earlier draft load.
            let created = summary_at("created", "New Task", "/work/alpha");
            let task_mcp = vec![
                draft_mcp_row(mcp_server("docs", true)),
                draft_mcp_row(mcp_server("wiki", false)),
                external_agent_row("codex", true, true),
            ];
            assert_eq!(
                this.new_session_changes(&created, &task_mcp),
                NewSessionChanges {
                    mode: None,
                    mcp: vec![
                        DraftMcpChange {
                            name: "wiki".to_string(),
                            kind: AgentSessionIntegrationKind::Mcp,
                            enabled: true,
                        },
                        DraftMcpChange {
                            name: "codex".to_string(),
                            kind: AgentSessionIntegrationKind::ExternalAgent,
                            enabled: false,
                        },
                    ],
                }
            );

            let epoch = this.host_recovery.epoch;
            this.settle_new_session(created.clone(), task_mcp.clone(), generation, epoch, cx);
            assert!(this.session_setup_pending, "the apply is in flight");
            assert!(this.pending_first_send.is_some(), "nothing sent yet");
            assert_eq!(this.selected_session, None);
            assert!(!this.awaiting_first_token);

            // Once the task matches the composer the send goes out.
            let mut task_mcp = task_mcp;
            task_mcp[1].enabled = true;
            task_mcp[2].enabled = false;
            assert!(this.new_session_changes(&created, &task_mcp).is_empty());
            this.settle_new_session(created, task_mcp, generation, epoch, cx);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert!(this.awaiting_first_token, "the send was dispatched");
        });
    }

    /// The host's saved choices, not a capability guess, decide whether
    /// an explicit draft opt-out needs an idempotent disable.
    #[gpui::test]
    fn test_first_send_reconciles_opt_out_with_the_created_tasks_choices(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = true;
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, true)]);
            this.toggle_session_mcp(
                "codex".to_string(),
                AgentSessionIntegrationKind::ExternalAgent,
                false,
                cx,
            );
            let created = summary_at("created", "New Task", "/work/alpha");

            // This is the important current-host case, including a remote
            // host while optional discovery is unavailable: it seeded ON.
            let current = vec![external_agent_row("codex", true, true)];
            assert_eq!(
                this.new_session_changes(&created, &current).mcp,
                vec![DraftMcpChange {
                    name: "codex".into(),
                    kind: AgentSessionIntegrationKind::ExternalAgent,
                    enabled: false,
                }]
            );
            // An older host is already off; sending the disable would also
            // be harmless, but is unnecessary.
            let legacy = vec![external_agent_row("codex", false, true)];
            assert!(this.new_session_changes(&created, &legacy).is_empty());
        });
    }

    /// Reconciling a default with an older host does not turn setup into
    /// a blocker. A deliberate manual enable retains the existing error.
    #[gpui::test]
    fn test_first_send_does_not_treat_an_unavailable_default_as_an_opt_in(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = true;
            let created = summary_at("created", "New Task", "/work/alpha");

            // Available defaults are still explicitly selected on an older
            // host, preserving the compatible implementation of the feature.
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, true)]);
            let legacy = vec![external_agent_row("codex", false, true)];
            assert_eq!(
                this.new_session_changes(&created, &legacy).mcp,
                vec![DraftMcpChange {
                    name: "codex".into(),
                    kind: AgentSessionIntegrationKind::ExternalAgent,
                    enabled: true,
                }]
            );

            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, false)]);
            let unavailable = vec![external_agent_row("codex", false, false)];
            assert!(
                this.new_session_changes(&created, &unavailable).is_empty(),
                "a non-seeding host's off row is left off, rather than failing setup"
            );
            // The provider can also become unavailable after the older
            // host's draft was populated; its fresh row is authoritative.
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, true)]);
            assert!(
                this.new_session_changes(&created, &unavailable).is_empty(),
                "a stale available draft does not try to enable an unavailable provider"
            );
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, false)]);
            this.toggle_session_mcp(
                "codex".to_string(),
                AgentSessionIntegrationKind::ExternalAgent,
                false,
                cx,
            );
            this.toggle_session_mcp(
                "codex".to_string(),
                AgentSessionIntegrationKind::ExternalAgent,
                true,
                cx,
            );
            assert_eq!(
                this.new_session_changes(&created, &unavailable).mcp,
                vec![DraftMcpChange {
                    name: "codex".into(),
                    kind: AgentSessionIntegrationKind::ExternalAgent,
                    enabled: true,
                }],
                "a deliberate enable retains its setup validation"
            );
        });
    }

    /// A fast send can finish creating before the draft's defaults land.
    /// Those late rows describe defaults, not new manual enable requests.
    #[gpui::test]
    fn test_defaults_arriving_during_create_do_not_override_the_host_snapshot(
        cx: &mut TestAppContext,
    ) {
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            this.selected_session = None;
            this.draft = true;
            this.session_setup_pending = true;
            this.draft_mcp_defaults = None;
            this.session_mcp.clear();
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, false)]);
            assert!(this.draft_mcp_changes.is_empty());

            let created = summary_at("created", "New Task", "/work/alpha");
            let seeded = vec![external_agent_row("codex", true, false)];
            assert!(this.new_session_changes(&created, &seeded).is_empty());
        });
    }

    /// Settings may have disabled a provider since the draft loaded. The
    /// host omits its row; that is not an instruction to enable it again.
    #[gpui::test]
    fn test_first_send_leaves_a_host_disabled_external_default_off(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            this.selected_session = None;
            this.draft = true;
            this.set_draft_mcp_defaults(vec![external_agent_row("codex", true, true)]);
            let created = summary_at("created", "New Task", "/work/alpha");
            assert!(this.new_session_changes(&created, &[]).is_empty());
        });
    }

    /// A legacy custom CUA spelling normalizes to the real host identity.
    /// Installing the returned rows must finish reconciliation, not loop.
    #[gpui::test]
    fn test_first_send_cua_aliases_converge_on_the_host_row(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            this.selected_session = None;
            this.draft = true;
            // With no integration catalog, the legacy custom name remains.
            this.set_draft_mcp_defaults(draft_mcp_rows(vec![mcp_server("Cua Driver", true)], &[]));
            let created = summary_at("created", "New Task", "/work/alpha");
            let disabled = vec![draft_mcp_row(mcp_server("cua-driver", false))];
            assert_eq!(
                this.new_session_changes(&created, &disabled).mcp,
                vec![DraftMcpChange {
                    name: "Cua Driver".into(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    enabled: true,
                }]
            );
            let enabled = vec![draft_mcp_row(mcp_server("cua-driver", true))];
            assert!(
                this.new_session_changes(&created, &enabled).is_empty(),
                "the host's canonical row satisfies the alias, so the next settle sends"
            );
        });
    }

    /// A composer setting that fails to apply keeps the created task,
    /// opens it, shows the error, and sends nothing: the text stays for
    /// the user to fix the setting and send again. Before, the send ran
    /// anyway with only a warning.
    #[gpui::test]
    fn test_failed_restriction_keeps_the_task_and_sends_nothing(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(absolute_fixture_root("work"));
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            this.session_setup_pending = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "hello".to_string(),
                steer: false,
            });
            let generation = this.selection_generation;

            let epoch = this.host_recovery.epoch;
            this.fail_new_session_setup(
                summary_at("created", "New Task", &absolute_fixture_root("work")),
                "Could not change the mode: boom".into(),
                generation,
                epoch,
                cx,
            );

            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert!(!this.draft);
            assert!(!this.awaiting_first_token, "nothing was sent");
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Could not change the mode: boom")
            );
            assert_eq!(this.composer.clone().unwrap().read(cx).text(), "hello");
            assert!(
                this.sessions.iter().any(|session| session.id == "created"),
                "the task stays in the list"
            );
        });
    }

    /// A paired computer released before remote mode changes refuses them.
    /// Changing an open task's chip puts it back. A new task opens in the
    /// mode that computer gave it, with the text kept and nothing sent, so
    /// it never runs in a mode the user did not see. Both say why in the
    /// interface's language.
    #[gpui::test]
    fn test_an_older_paired_computer_refuses_a_mode_change_in_the_interface_language(
        cx: &mut TestAppContext,
    ) {
        use maple_agent::agent::AgentPermissionMode;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        let reads = |notice: Option<&UiText>| {
            [
                (
                    "en",
                    "Could not change the mode: Update Maple on the remote computer first.",
                ),
                (
                    "es",
                    "No se pudo cambiar el modo: Primero actualiza Maple en la computadora remota.",
                ),
            ]
            .into_iter()
            .all(|(locale, text)| {
                crate::ui::i18n::apply_preference(Some(locale));
                notice.map(UiText::resolve).as_deref() == Some(text)
            })
        };
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::Auto;
            this.finish_permission_mode_change(
                "s1",
                AgentPermissionMode::ReadOnly,
                Err(refusal()),
                cx,
            );
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "the chip goes back"
            );
            assert!(reads(this.notice.as_ref()));
            crate::ui::i18n::apply_preference(Some("en"));

            this.notice = None;
            this.selected_session = None;
            this.new_session(cx);
            this.permission_mode = AgentPermissionMode::ReadOnly;
            this.session_setup_pending = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "hello".to_string(),
                steer: false,
            });
            let generation = this.selection_generation;
            let mut created = summary_at("created", "New Task", &root);
            created.permission_mode = AgentPermissionMode::FullAccess;
            let failure = refusal().with_context(
                "chat-mode-change-error",
                vec![],
                Some("Could not change the mode: update the remote computer".into()),
            );
            let epoch = this.host_recovery.epoch;
            this.fail_new_session_setup(created, failure.into(), generation, epoch, cx);
            assert!(!this.awaiting_first_token, "nothing was sent");
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::FullAccess,
                "the chip shows the mode the computer gave the task"
            );
            assert_eq!(this.composer.clone().unwrap().read(cx).text(), "hello");
            assert!(reads(this.notice.as_ref()));
            crate::ui::i18n::apply_preference(Some("en"));
        });
    }

    /// Mode steps go to the host one at a time: a step made while another
    /// is on its way waits for that answer, and only the latest waiting step
    /// is sent. A stale answer or update never moves the chip off the step
    /// still to come.
    #[gpui::test]
    fn mode_steps_go_one_at_a_time(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;

            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            let save = &this.mode_saves["s1"];
            assert_eq!(save.sent, AgentPermissionMode::Auto, "one change goes");
            assert_eq!(
                save.next,
                Some(AgentPermissionMode::ReadOnly),
                "the next waits for its answer"
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);

            // The host reports the first step while the second waits.
            let mut auto = task.clone();
            auto.permission_mode = AgentPermissionMode::Auto;
            this.upsert_session(auto.clone(), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "an update for the earlier step leaves the chip on the later one"
            );
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Ok(auto), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            let save = &this.mode_saves["s1"];
            assert_eq!(
                (save.sent, save.next),
                (AgentPermissionMode::ReadOnly, None),
                "the waiting step goes once the first is answered"
            );

            // Stepping back to the mode on its way sends nothing more.
            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            assert_eq!(this.mode_saves["s1"].next, None);
        });
    }

    /// A refused step, such as one an older paired computer cannot make,
    /// drops the steps waiting behind it and puts the chip back on the mode
    /// the task has, never on a step between.
    #[gpui::test]
    fn a_refused_step_leaves_the_chip_on_the_tasks_own_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Err(refusal()), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::FullAccess,
                "the chip shows the task's mode, not the step between"
            );
            assert!(this.mode_saves.is_empty(), "the waiting step is dropped");
            assert!(this.notice.is_some(), "and says why");
        });
    }

    /// A change whose answer is lost once the request may have reached the
    /// host, as when the connection drops or the reply times out, may have
    /// been made. The chip shows the mode that allows more, nothing starts
    /// on the task, and the host's word on the task's mode, read afresh,
    /// settles both: here it made the first change and not the second.
    #[gpui::test]
    fn a_lost_mode_answer_waits_for_the_tasks_mode(cx: &mut TestAppContext) {
        use crate::ui::chat::composer::PrimaryAction;
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = ReadOnly;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = ReadOnly;
            let composer = this.composer.clone().unwrap();
            let sent = |this: &ChatScreen| {
                this.sending_previews
                    .values()
                    .any(|send| send.session.as_deref() == Some("s1"))
            };
            let send = |this: &ChatScreen| this.primary_action(false, false, false, true, true);
            let with_mode = |mode| {
                let mut task = task.clone();
                task.permission_mode = mode;
                task
            };
            let lost = |code: &str, message: &str| {
                Err(UiFailure::Host(crate::backend::HostFailure::new(
                    code, message,
                )))
            };

            // Full access goes out; the host saves it, and its answer is lost.
            this.set_permission_mode(FullAccess, cx);
            this.land_permission_mode(
                "s1",
                ReadOnly,
                lost(
                    "host-disconnected-retry",
                    "The Maple host disconnected. Reconnect before retrying.",
                ),
                cx,
            );
            assert_eq!(
                this.permission_mode, FullAccess,
                "the chip never shows less than the task may have"
            );
            assert!(this.mode_saves.is_empty());
            assert!(this.notice.is_some(), "and says it could not confirm");
            assert_eq!(send(this), PrimaryAction::Idle, "Send waits, disabled");
            composer.update(cx, |input, cx| input.set_text("clean the build", cx));
            this.send_text("clean the build".into(), cx);
            this.steer_text("clean the build".into(), cx);
            assert!(!sent(this), "nothing starts until the host says");
            assert_eq!(composer.read(cx).text(), "clean the build");
            let read = this.mode_unconfirmed["s1"].read;
            let epoch = this.host_epoch();
            this.land_task_mode("s1", read, epoch, Ok(Some(with_mode(FullAccess))), cx);
            assert_eq!(this.permission_mode, FullAccess);
            assert_eq!(send(this), PrimaryAction::Send);

            // Read only goes out and times out before it reaches the host.
            this.set_permission_mode(ReadOnly, cx);
            this.land_permission_mode(
                "s1",
                FullAccess,
                lost("unknown", "Remote request header timed out"),
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess);
            assert!(this.selected_mode_change_pending());
            // An older read's answer does not settle it.
            this.land_task_mode("s1", read, epoch, Ok(Some(with_mode(ReadOnly))), cx);
            assert!(this.selected_mode_change_pending());
            let read = this.mode_unconfirmed["s1"].read;
            this.land_task_mode("s1", read, epoch, Err(UiFailure::from("timed out")), cx);
            assert!(
                this.selected_mode_change_pending(),
                "a read that fails leaves it waiting"
            );
            this.land_task_mode("s1", read, epoch, Ok(Some(with_mode(FullAccess))), cx);
            assert_eq!(this.permission_mode, FullAccess, "the task's own mode");
            assert!(!this.selected_mode_change_pending());
            this.send_text("clean the build".into(), cx);
            assert!(sent(this), "and the draft sends under it");
        });
    }

    /// From a host that numbers its mode changes, a change whose answer is
    /// lost is settled by a report of the task numbered after its mode as
    /// the change went out, whichever brings it. An older one, an event or
    /// the task's mode read afresh, keeps the chip on the mode that allows
    /// more and the task's work waiting, since the change may still be
    /// made. A change sent before a reconnect whose answer is lost waits
    /// too; a read asked before the reconnect settles nothing, and the one
    /// asked since takes the computer's word.
    #[gpui::test]
    fn a_lost_mode_answer_waits_for_a_report_numbered_after_it(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let lost = || {
            Err(UiFailure::Host(crate::backend::HostFailure::new(
                "host-disconnected-retry",
                "The Maple host disconnected. Reconnect before retrying.",
            )))
        };
        let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 4);
        let upload = chat.update(cx, |this, cx| {
            this.booting = false;
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let upload = prepare_upload(this, "files", "s1", cx);
            this.set_permission_mode(FullAccess, cx);
            this.land_permission_mode("s1", ReadOnly, lost(), cx);
            assert_eq!(this.permission_mode, FullAccess);
            assert!(this.selected_mode_change_pending());
            // An event no newer than the mode the change replaced.
            this.apply_service_event(numbered_update(&task, ReadOnly, 4), cx);
            assert_eq!(
                this.permission_mode, FullAccess,
                "the chip never shows less than the task may have"
            );
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
            let read = this.mode_unconfirmed["s1"].read;
            let epoch = this.host_epoch();
            this.land_task_mode(
                "s1",
                read,
                epoch,
                Ok(Some(numbered(&task, ReadOnly, 4))),
                cx,
            );
            assert!(
                this.selected_mode_change_pending(),
                "the change may still be made"
            );
            assert_eq!(this.permission_mode, FullAccess);
            this.dispatch_prepared_uploads(cx);
            assert!(!upload.handed_off(), "the task's work waits");
            // Another window's change, numbered after this one went out.
            this.apply_service_event(numbered_update(&task, ReadOnly, 5), cx);
            assert!(!this.selected_mode_change_pending(), "the mode is known");
            assert_eq!(this.permission_mode, ReadOnly);
            upload
        });
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            assert!(upload.handed_off(), "and the work waiting for it goes");

            // Full access goes out, the connection ends, and the answer is lost.
            let sent = this.host_epoch();
            this.set_permission_mode(FullAccess, cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&task, ReadOnly, 2)),
                this.selection_generation,
                cx,
            );
            this.answer_permission_mode("s1", ReadOnly, sent, lost(), cx);
            assert!(this.mode_saves.is_empty());
            assert!(this.selected_mode_change_pending(), "it may have been made");
            assert_eq!(this.permission_mode, FullAccess);
            let read = this.mode_unconfirmed["s1"].read;
            this.land_task_mode("s1", read, sent, Ok(Some(numbered(&task, ReadOnly, 9))), cx);
            assert!(
                this.selected_mode_change_pending(),
                "a read from before the reconnect settles nothing"
            );
            let now = this.host_epoch();
            this.land_task_mode(
                "s1",
                read,
                now,
                Ok(Some(numbered(&task, FullAccess, 3))),
                cx,
            );
            assert!(!this.selected_mode_change_pending());
            assert_eq!(this.permission_mode, FullAccess, "the computer's word");

            // A step that waited behind an answered one went out after it:
            // that answer's number says nothing of whether the step was made.
            this.set_permission_mode(ReadOnly, cx);
            this.set_permission_mode(FullAccess, cx);
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 4)), cx);
            this.land_permission_mode("s1", ReadOnly, lost(), cx);
            assert!(this.selected_mode_change_pending());
            assert_eq!(this.permission_mode, FullAccess);
        });
    }

    /// A refused second step goes back to the mode the first one gave the
    /// task, even when the screen holds no row for the task to read it
    /// from, and such a task's chip still follows what its computer says.
    #[gpui::test]
    fn a_refused_second_step_goes_back_to_the_first(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            let mut auto = task.clone();
            auto.permission_mode = AgentPermissionMode::Auto;
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Ok(auto), cx);
            // A list that lacks the task replaces the rows meanwhile.
            this.sessions.clear();
            let before = this.mode_saves["s1"].before;
            this.land_permission_mode("s1", before, Err(refusal()), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::Auto,
                "the chip shows the mode the task has, not the one before it"
            );

            // Still without a row, the computer reports another change.
            let mut read_only = task;
            read_only.permission_mode = AgentPermissionMode::ReadOnly;
            this.upsert_session(read_only, cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "a task the screen had no row for still shows its computer's mode"
            );
        });
    }

    /// A reconnect reopens the task from the host's answer, which carries no
    /// task list. The task's row takes that answer too: a refused mode step
    /// goes back to the row's mode, and the mode may have changed elsewhere
    /// while this window was away.
    #[gpui::test]
    fn a_reconnect_brings_the_open_tasks_row_up_to_date(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::Auto;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::Auto;
            // Set to Full access on the computer while this window was away.
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: None,
                        recent_roots: Vec::new(),
                        latest: None,
                        sessions: Vec::new(),
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: true,
                        project_root: None,
                        model: None,
                        active_runs: std::collections::HashMap::new(),
                    },
                    selected: Some(maple_agent::agent::AgentSessionDetail {
                        timeline_revision: 1,
                        session: task,
                        timeline: Vec::new(),
                        mcp_errors: Vec::new(),
                        queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                            revision: 1,
                            items: Vec::new(),
                        },
                    }),
                },
                this.selection_generation,
                cx,
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);
            let mode_in = |sessions: &[AgentSessionSummary]| {
                sessions
                    .iter()
                    .find(|task| task.id == "s1")
                    .map(|task| task.permission_mode)
            };
            assert_eq!(
                mode_in(&this.sessions),
                Some(AgentPermissionMode::FullAccess),
                "the task's row takes the host's answer"
            );
            assert_eq!(
                mode_in(&this.sidebar.read(cx).navigation_sessions()),
                Some(AgentPermissionMode::FullAccess),
                "and so does the sidebar's, which a page refresh keeps"
            );
        });
    }

    /// Nothing starts on a task while a mode change for it is on its way:
    /// the host still enforces the mode the change replaces. Enter, a steer
    /// and a skill all wait, Send shows it, and the draft stays. Once the
    /// change lands one Enter sends it; a refused change sends nothing and
    /// leaves the draft to send.
    #[gpui::test]
    fn a_send_waits_for_the_tasks_mode_change(cx: &mut TestAppContext) {
        use crate::ui::chat::composer::PrimaryAction;
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.slash_commands = vec![AgentSlashCommand {
                name: "deploy".to_string(),
                description: "Deploy the app".to_string(),
                input_hint: None,
            }];
            let composer = this.composer.clone().unwrap();
            let sent = |this: &ChatScreen| {
                this.sending_previews
                    .values()
                    .any(|send| send.session.as_deref() == Some("s1"))
            };
            let with_mode = |mode| {
                let mut task = task.clone();
                task.permission_mode = mode;
                task
            };
            let send = |this: &ChatScreen| this.primary_action(false, false, false, true, true);

            // Full access, then Auto and Read only while the first is on its way.
            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            assert_eq!(send(this), PrimaryAction::Idle, "Send waits, disabled");
            composer.update(cx, |input, cx| input.set_text("clean the build", cx));
            this.send_text("clean the build".into(), cx);
            this.steer_text("clean the build".into(), cx);
            assert!(!sent(this), "nothing starts while the host has Full access");
            assert_eq!(
                composer.read(cx).text(),
                "clean the build",
                "the draft stays"
            );
            // A skill waits before it is resolved, so its answer cannot
            // start it once the change is refused.
            composer.update(cx, |input, cx| input.set_text("/deploy staging", cx));
            this.send_text("/deploy staging".into(), cx);
            assert_eq!(this.notice, None, "no skill is loading");
            assert_eq!(composer.read(cx).text(), "/deploy staging");
            composer.update(cx, |input, cx| input.set_text("clean the build", cx));

            this.land_permission_mode(
                "s1",
                AgentPermissionMode::FullAccess,
                Ok(with_mode(AgentPermissionMode::Auto)),
                cx,
            );
            this.send_text("clean the build".into(), cx);
            assert!(!sent(this), "nor under Auto, while Read only is on its way");
            let before = this.mode_saves["s1"].before;
            this.land_permission_mode(
                "s1",
                before,
                Ok(with_mode(AgentPermissionMode::ReadOnly)),
                cx,
            );
            assert!(!sent(this), "a change that lands sends nothing itself");
            assert_eq!(composer.read(cx).text(), "clean the build");
            assert_eq!(send(this), PrimaryAction::Send);
            this.send_text("clean the build".into(), cx);
            assert!(
                sent(this),
                "one Enter sends once the task has the mode the chip shows"
            );
            assert_eq!(composer.read(cx).text(), "");

            // A refused change sends nothing; the message stays a draft.
            this.sending_previews.clear();
            this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
            composer.update(cx, |input, cx| input.set_text("and again", cx));
            this.steer_text("and again".into(), cx);
            assert!(!sent(this), "a steer waits too");
            this.land_permission_mode("s1", AgentPermissionMode::ReadOnly, Err(refusal()), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "the chip shows the mode the task has"
            );
            assert!(
                !sent(this),
                "nothing goes under a mode the user did not see"
            );
            assert_eq!(composer.read(cx).text(), "and again");
        });
    }

    /// A queued message's edit submitted while the task's mode change is on
    /// its way waits like any send. Escape then puts back the draft the
    /// edit stashed, and the change landing sends neither of them.
    #[gpui::test]
    fn a_queue_edit_dropped_while_the_mode_saves_sends_nothing(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            let composer = this.composer.clone().unwrap();
            this.queue_edit = Some(QueueEdit {
                queue_id: "q1".to_string(),
                draft: "half a thought".to_string(),
            });
            composer.update(cx, |input, cx| {
                input.set_text("the queued message, edited", cx)
            });

            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.send_text("the queued message, edited".into(), cx);
            assert!(this.sending_previews.is_empty(), "the edit waits");
            assert!(this.queue_edit.is_some(), "and is still open");
            this.escape(cx);
            assert!(this.queue_edit.is_none());
            assert_eq!(composer.read(cx).text(), "half a thought");

            let mut read_only = task;
            read_only.permission_mode = AgentPermissionMode::ReadOnly;
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Ok(read_only), cx);
            assert!(
                this.sending_previews.is_empty(),
                "the draft the user never sent stays unsent"
            );
            assert_eq!(composer.read(cx).text(), "half a thought");
        });
    }

    /// A queued message's Steer waits while the task's mode change is on
    /// its way, as Send does: it asks the host for nothing, and the message
    /// stays queued for a Steer once the change lands.
    #[gpui::test]
    fn a_queued_steer_waits_for_the_tasks_mode_change(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.active_runs.insert("s1".into(), "r1".into());
            this.set_queue(vec![maple_agent::agent::AgentQueuedMessage {
                queue_id: "q1".into(),
                message_id: "m1".into(),
                session_id: "s1".into(),
                text: "then deploy".into(),
                attachments: Vec::new(),
                created_ms: 0,
            }]);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.steer_queued("q1", cx);
            assert!(!this.queue_busy, "the steer does not start");
            assert!(this.sending_previews.is_empty());
            assert_eq!(this.queue.len(), 1, "the message stays queued");
        });
    }

    /// A mode change begun after a Steer's click, while the Steer fetches
    /// its message, holds it too: the message stays queued, unsent, and
    /// Steer is there again once the change lands.
    #[gpui::test]
    fn a_mode_change_begun_during_a_steers_fetch_keeps_it_queued(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::FullAccess;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.active_runs.insert("s1".into(), "r1".into());
            let queued = maple_agent::agent::AgentQueuedMessage {
                queue_id: "q1".into(),
                message_id: "m1".into(),
                session_id: "s1".into(),
                text: "then deploy".into(),
                attachments: Vec::new(),
                created_ms: 0,
            };
            this.set_queue(vec![queued.clone()]);
            // The click finds no change on its way and fetches the message;
            // the change begins before the fetch answers.
            this.steer_queued("q1", cx);
            assert!(this.queue_busy, "the steer fetches its message");
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            let generation = this.selection_generation;
            this.land_queued_steer(generation, "s1", "q1".into(), Ok(queued), cx);
            assert!(!this.queue_busy);
            assert!(this.sending_previews.is_empty(), "nothing is sent");
            assert_eq!(this.queue.len(), 1, "the message stays queued");

            task.permission_mode = AgentPermissionMode::ReadOnly;
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Ok(task), cx);
            this.steer_queued("q1", cx);
            assert!(this.queue_busy, "Steer is there again");
        });
    }

    /// A mode change on its way belongs to its task: another task opened
    /// meanwhile shows its own mode, the change's answer, a refusal too,
    /// lands on its own task alone, and coming back shows the mode that task
    /// has.
    #[gpui::test]
    fn a_mode_change_on_its_way_stays_with_its_task(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        chat.update(cx, |this, cx| {
            let mut one = summary_at("s1", "One", &root);
            one.permission_mode = AgentPermissionMode::FullAccess;
            let mut two = summary_at("s2", "Two", &root);
            two.permission_mode = AgentPermissionMode::Auto;
            this.sessions = vec![one.clone(), two.clone()];
            this.set_active_session(one.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);

            // A refused change, answered while another task is open.
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.set_active_session(two.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::Auto, "Two's own");
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Err(refusal()), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::Auto,
                "One's refusal leaves Two's chip alone"
            );
            assert!(this.mode_saves.is_empty());
            this.set_active_session(one.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::FullAccess,
                "One shows the mode it kept"
            );

            // Back before the answer: the chip shows the change on its way.
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.set_active_session(two.clone(), Vec::new(), HashMap::new(), cx);
            this.set_active_session(one.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            let mut read_only = one.clone();
            read_only.permission_mode = AgentPermissionMode::ReadOnly;
            this.land_permission_mode("s1", AgentPermissionMode::FullAccess, Ok(read_only), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);

            // Two steps, the second refused, both answered on Two, which is
            // on Read only by now: a mode neither step leaves on its chip.
            this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
            this.set_permission_mode(AgentPermissionMode::Auto, cx);
            two.permission_mode = AgentPermissionMode::ReadOnly;
            this.upsert_session(two.clone(), cx);
            this.set_active_session(two.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            let mut full = one.clone();
            full.permission_mode = AgentPermissionMode::FullAccess;
            this.land_permission_mode("s1", AgentPermissionMode::ReadOnly, Ok(full), cx);
            assert_eq!(
                this.mode_saves["s1"].sent,
                AgentPermissionMode::Auto,
                "One's waiting step still goes"
            );
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "Two's own"
            );
            let before = this.mode_saves["s1"].before;
            this.land_permission_mode("s1", before, Err(refusal()), cx);
            assert!(this.mode_saves.is_empty());
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "Two's own"
            );
            this.set_active_session(one, Vec::new(), HashMap::new(), cx);
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::FullAccess,
                "One shows the step its computer took"
            );
        });
    }

    /// A host that does not number its mode changes (Agent 0.0.29 and
    /// earlier) reports one in an event and answers it on its own. An
    /// answer arriving after a newer change, such as another window's,
    /// leaves the chip and the row on that change; one for a change the
    /// host made after another window's still lands.
    #[gpui::test]
    fn a_late_mode_answer_never_undoes_a_newer_change(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::Auto;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::Auto;
            let with_mode = |mode| {
                let mut task = task.clone();
                task.permission_mode = mode;
                task
            };
            let updated = |mode| AgentServiceEvent::SessionUpdated {
                session_id: "s1".into(),
                run_id: None,
                session: with_mode(mode),
            };
            let row_mode = |this: &ChatScreen| {
                this.sessions
                    .iter()
                    .find(|task| task.id == "s1")
                    .map(|task| task.permission_mode)
            };

            // This window's Read only, then another window's Full access.
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            this.apply_service_event(updated(AgentPermissionMode::FullAccess), cx);
            this.land_permission_mode(
                "s1",
                AgentPermissionMode::Auto,
                Ok(with_mode(AgentPermissionMode::ReadOnly)),
                cx,
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);
            assert_eq!(row_mode(this), Some(AgentPermissionMode::FullAccess));

            // Another window's Auto lands on the host first, so this answer
            // is the newer one, before its own event arrives.
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.apply_service_event(updated(AgentPermissionMode::Auto), cx);
            this.land_permission_mode(
                "s1",
                AgentPermissionMode::FullAccess,
                Ok(with_mode(AgentPermissionMode::ReadOnly)),
                cx,
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            assert_eq!(row_mode(this), Some(AgentPermissionMode::ReadOnly));
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
        });
    }

    /// From a host that does not number its mode changes, events older than
    /// a change can report its mode too, such as another window's change and
    /// its undoing before this one. When the answer and the events disagree,
    /// the order cannot be told, so the chip takes the mode that allows more
    /// until the next event: it never shows less access than the host may
    /// give, so nothing is sent believing it.
    #[gpui::test]
    fn an_answer_the_events_disagree_with_never_shows_less_access(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let mut task = summary_at("s1", "Task", &root);
            task.permission_mode = AgentPermissionMode::ReadOnly;
            this.sessions = vec![task.clone()];
            this.selected_session = Some("s1".into());
            this.permission_mode = AgentPermissionMode::ReadOnly;
            let with_mode = |mode| {
                let mut task = task.clone();
                task.permission_mode = mode;
                task
            };
            let updated = |mode| AgentServiceEvent::SessionUpdated {
                session_id: "s1".into(),
                run_id: None,
                session: with_mode(mode),
            };
            let row_mode = |this: &ChatScreen| {
                this.sessions
                    .iter()
                    .find(|task| task.id == "s1")
                    .map(|task| task.permission_mode)
            };

            // Another window's Full access and its Read only land before
            // this window's Full access, whose own event is still to come.
            this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
            this.apply_service_event(updated(AgentPermissionMode::FullAccess), cx);
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            this.land_permission_mode(
                "s1",
                AgentPermissionMode::ReadOnly,
                Ok(with_mode(AgentPermissionMode::FullAccess)),
                cx,
            );
            assert!(this.mode_saves.is_empty(), "sends are open again");
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::FullAccess,
                "the chip shows the access the task has"
            );
            assert_eq!(row_mode(this), Some(AgentPermissionMode::FullAccess));
            this.apply_service_event(updated(AgentPermissionMode::FullAccess), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);

            // The same events and answer when the Read only came after this
            // change: the chip still shows more until the next event says.
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            this.set_permission_mode(AgentPermissionMode::FullAccess, cx);
            this.apply_service_event(updated(AgentPermissionMode::FullAccess), cx);
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            this.land_permission_mode(
                "s1",
                AgentPermissionMode::ReadOnly,
                Ok(with_mode(AgentPermissionMode::FullAccess)),
                cx,
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::FullAccess);
            this.apply_service_event(updated(AgentPermissionMode::ReadOnly), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
        });
    }

    /// A task summary from a host that numbers its mode changes.
    fn numbered(
        task: &AgentSessionSummary,
        mode: maple_agent::agent::AgentPermissionMode,
        revision: u64,
    ) -> AgentSessionSummary {
        let mut task = task.clone();
        task.permission_mode = mode;
        task.permission_mode_revision = Some(revision);
        task
    }

    fn numbered_update(
        task: &AgentSessionSummary,
        mode: maple_agent::agent::AgentPermissionMode,
        revision: u64,
    ) -> AgentServiceEvent {
        AgentServiceEvent::SessionUpdated {
            session_id: task.id.clone(),
            run_id: None,
            session: numbered(task, mode, revision),
        }
    }

    fn row_mode(this: &ChatScreen, id: &str) -> Option<maple_agent::agent::AgentPermissionMode> {
        this.sessions
            .iter()
            .find(|task| task.id == id)
            .map(|task| task.permission_mode)
    }

    /// The host numbers its mode changes, so an event older than an answer
    /// already heard, such as one buffered behind it, never puts the chip
    /// back on a mode the host no longer has, even once sends are open
    /// again; the change's own event, the same number, changes nothing.
    #[gpui::test]
    fn an_older_event_after_the_answer_leaves_the_chip_on_the_answer(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(
                &summary_at("s1", "Task", &root),
                AgentPermissionMode::FullAccess,
                4,
            );
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            this.land_permission_mode(
                "s1",
                AgentPermissionMode::FullAccess,
                Ok(numbered(&task, AgentPermissionMode::ReadOnly, 5)),
                cx,
            );
            assert!(!this.selected_mode_change_pending(), "sends are open");
            // Another window's earlier change, delivered late.
            this.apply_service_event(
                numbered_update(&task, AgentPermissionMode::FullAccess, 4),
                cx,
            );
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            assert_eq!(row_mode(this, "s1"), Some(AgentPermissionMode::ReadOnly));
            assert_eq!(
                row_mode_in_sidebar(this, "s1", cx),
                Some(AgentPermissionMode::ReadOnly),
                "nor the sidebar's row"
            );
            this.apply_service_event(numbered_update(&task, AgentPermissionMode::ReadOnly, 5), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::ReadOnly);
            // The task opened again from a snapshot read before the answer.
            this.set_active_session(
                numbered(&task, AgentPermissionMode::FullAccess, 4),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "an older snapshot keeps the newer mode"
            );
            // A newer change from elsewhere still lands.
            this.apply_service_event(numbered_update(&task, AgentPermissionMode::Auto, 6), cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::Auto);
            // So does a run's update, and one with no number leaves it.
            let mut unnumbered = task.clone();
            unnumbered.permission_mode_revision = None;
            this.upsert_session(unnumbered, cx);
            assert_eq!(this.permission_mode, AgentPermissionMode::Auto);
        });
    }

    fn row_mode_in_sidebar(
        this: &ChatScreen,
        id: &str,
        cx: &gpui::App,
    ) -> Option<maple_agent::agent::AgentPermissionMode> {
        this.sidebar
            .read(cx)
            .navigation_sessions()
            .iter()
            .find(|task| task.id == id)
            .map(|task| task.permission_mode)
    }

    /// This window's change and another window's, numbered by the host, in
    /// every order the answer and the two events can arrive: the chip ends
    /// on whichever the host made last.
    #[gpui::test]
    fn another_windows_change_wins_or_loses_by_its_number(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{self, Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        // `Answer` is this window's reply; the events come in host order.
        #[derive(Clone, Copy, Debug)]
        enum Heard {
            Answer,
            Event(usize),
        }
        use Heard::{Answer, Event};
        // This window picks Read only; the host's changes in its order, the
        // one that is this window's, the order heard, and the mode the
        // host ends on.
        type Case = (
            &'static str,
            &'static [(AgentPermissionMode, u64)],
            usize,
            &'static [Heard],
            AgentPermissionMode,
        );
        const AFTER: &[(AgentPermissionMode, u64)] = &[(ReadOnly, 2), (FullAccess, 3)];
        const FIRST: &[(AgentPermissionMode, u64)] = &[(FullAccess, 2), (ReadOnly, 3)];
        // The other window's Read only and its Full access, then this one's.
        const TWICE: &[(AgentPermissionMode, u64)] =
            &[(ReadOnly, 2), (FullAccess, 3), (ReadOnly, 4)];
        let cases: [Case; 7] = [
            (
                "the other's after",
                AFTER,
                0,
                &[Event(0), Event(1), Answer],
                FullAccess,
            ),
            (
                "the other's after",
                AFTER,
                0,
                &[Answer, Event(0), Event(1)],
                FullAccess,
            ),
            (
                "the other's after",
                AFTER,
                0,
                &[Event(0), Answer, Event(1)],
                FullAccess,
            ),
            (
                "the other's first",
                FIRST,
                1,
                &[Event(0), Answer, Event(1)],
                ReadOnly,
            ),
            (
                "the other's first",
                FIRST,
                1,
                &[Answer, Event(0), Event(1)],
                ReadOnly,
            ),
            (
                "the other's first",
                FIRST,
                1,
                &[Event(0), Event(1), Answer],
                ReadOnly,
            ),
            // Without numbers, the answer and the Full access between would
            // leave Full access shown until this change's own event.
            (
                "the other's two first",
                TWICE,
                2,
                &[Event(0), Event(1), Answer],
                ReadOnly,
            ),
        ];
        for (index, (case, changes, ours, order, last)) in cases.into_iter().enumerate() {
            chat.update(cx, |this, cx| {
                let task = numbered(&summary_at(&format!("t{index}"), "Task", &root), Auto, 1);
                this.sessions = vec![task.clone()];
                this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
                this.set_permission_mode(ReadOnly, cx);
                for heard in order {
                    match *heard {
                        Answer => {
                            let (mode, revision) = changes[ours];
                            this.land_permission_mode(
                                &task.id,
                                Auto,
                                Ok(numbered(&task, mode, revision)),
                                cx,
                            );
                        }
                        Event(change) => {
                            let (mode, revision) = changes[change];
                            this.apply_service_event(numbered_update(&task, mode, revision), cx);
                        }
                    }
                }
                assert_eq!(this.permission_mode, last, "{case}, heard {order:?}");
                assert_eq!(
                    row_mode(this, &task.id),
                    Some(last),
                    "{case}, heard {order:?}"
                );
                assert!(!this.selected_mode_change_pending());
            });
        }
    }

    /// The mode chip's button as it is drawn: its accessible name and
    /// description, with its name shown and, as on a narrow composer,
    /// without.
    fn mode_button_words(this: &ChatScreen) -> [(String, Option<String>); 2] {
        use crate::ui::chat::composer_frame::StripFit;
        use gpui::Element as _;
        [StripFit::Full, StripFit::Icons].map(|fit| {
            let mut node = gpui::accesskit::Node::new(gpui::Role::Button);
            this.mode_button(fit).write_a11y_info(&mut node);
            (
                node.label().unwrap_or_default().to_string(),
                node.description().map(str::to_owned),
            )
        })
    }

    /// The chip's button while a change is on its way: the same accessible
    /// name and description at every width.
    fn pending_words(label: &str, note: &str) -> [(String, Option<String>); 2] {
        [0, 1].map(|_| (label.to_string(), Some(note.to_string())))
    }

    /// The chip's button once settled, which says nothing more.
    fn settled_words(label: &str) -> [(String, Option<String>); 2] {
        [0, 1].map(|_| (label.to_string(), None))
    }

    /// While a change is on its way, sent or waiting behind another, the
    /// chip shows the mode picked as pending and says the mode the task has
    /// still applies: a running turn's calls are judged by that one until
    /// the change lands. Sends wait meanwhile. Once the last step lands the
    /// chip settles on it. Its button says so to a screen reader, named or
    /// not.
    #[gpui::test]
    fn the_chip_shows_a_change_on_its_way_as_pending(cx: &mut TestAppContext) {
        use crate::ui::chat::composer::PrimaryAction;
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.active_runs.insert("s1".into(), "r1".into());
            assert_eq!(this.mode_chip().still_applies, None);
            assert_eq!(
                mode_button_words(this),
                settled_words("Permissions: Full access")
            );

            this.set_permission_mode(Auto, cx);
            this.set_permission_mode(ReadOnly, cx);
            assert_eq!(this.mode_saves["s1"].next, Some(ReadOnly), "a step waits");
            assert_eq!(
                this.mode_chip(),
                ModeChip {
                    mode: ReadOnly,
                    still_applies: Some(FullAccess),
                    may_apply: None,
                },
                "the chip shows the step to come, and what holds"
            );
            assert_eq!(
                mode_button_words(this),
                pending_words(
                    "Permissions: changing to Read only…",
                    "Full access still applies until the change is saved.",
                )
            );
            assert_eq!(
                [true, false].map(|named| this.mode_chip_tooltip(this.mode_chip(), named)),
                [
                    "Full access still applies until the change is saved.",
                    "Permissions: changing to Read only…\nFull access still applies until the change is saved.",
                ],
                "with only its spinner shown, the tooltip names the pick too"
            );
            // A draft typed during the run would queue or steer.
            assert_eq!(
                this.primary_action(true, false, false, true, true),
                PrimaryAction::Idle,
                "nothing new starts meanwhile"
            );

            // The first step lands; the waiting one is now on its way.
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, Auto, 2)), cx);
            assert_eq!(
                this.mode_chip(),
                ModeChip {
                    mode: ReadOnly,
                    still_applies: Some(Auto),
                    may_apply: None,
                }
            );
            // Its event comes before its answer: the computer has it, so
            // the chip settles, and sends wait for the answer.
            this.apply_service_event(numbered_update(&task, ReadOnly, 3), cx);
            assert_eq!(
                this.mode_chip(),
                ModeChip {
                    mode: ReadOnly,
                    still_applies: None,
                    may_apply: None,
                },
                "the mode in force is the one picked"
            );
            assert!(this.selected_mode_change_pending());
            this.land_permission_mode("s1", Auto, Ok(numbered(&task, ReadOnly, 3)), cx);
            assert_eq!(
                this.mode_chip(),
                ModeChip {
                    mode: ReadOnly,
                    still_applies: None,
                    may_apply: None,
                },
                "it settles"
            );
            assert_eq!(
                mode_button_words(this),
                settled_words("Permissions: Read only")
            );
            assert!(matches!(
                this.primary_action(true, false, false, true, true),
                PrimaryAction::Queue | PrimaryAction::Steer
            ));
        });
    }

    /// A pick undone before the computer answers: the task is in Read
    /// only, the user picks Full access and then Read only again. The
    /// computer may apply Full access before the step back reaches it, so
    /// the chip stays pending, says so, and keeps sends waiting, though the
    /// computer still reports the mode picked; it settles once the step
    /// back lands.
    #[gpui::test]
    fn undoing_a_pick_before_its_answer_keeps_the_chip_pending(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.set_permission_mode(FullAccess, cx);
            this.set_permission_mode(ReadOnly, cx);
            assert_eq!(this.mode_saves["s1"].next, Some(ReadOnly), "the undo waits");
            let pending = ModeChip {
                mode: ReadOnly,
                still_applies: Some(ReadOnly),
                may_apply: Some(FullAccess),
            };
            assert_eq!(this.mode_chip(), pending);
            assert_eq!(
                mode_button_words(this),
                pending_words(
                    "Permissions: changing to Read only…",
                    "Full access may apply until the change is saved.",
                )
            );
            assert!(this.selected_mode_change_pending());
            // Full access lands; the step back goes.
            this.land_permission_mode("s1", ReadOnly, Ok(numbered(&task, FullAccess, 2)), cx);
            assert_eq!(
                this.mode_chip(),
                ModeChip {
                    mode: ReadOnly,
                    still_applies: Some(FullAccess),
                    may_apply: None,
                }
            );
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 3)), cx);
            assert_eq!(this.mode_chip().still_applies, None, "it settles");
            assert!(!this.selected_mode_change_pending());
        });
    }

    /// A change on its way shows its spinner only once it has taken the
    /// moment quick work gets, so one that lands at once never flashes it,
    /// and a step that follows keeps the first's start. Its muted ink and
    /// words say it is pending from the first frame.
    #[gpui::test]
    fn the_chips_spinner_waits_a_moment(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        use std::time::Duration;
        struct Clock(std::time::Instant);
        impl Clock {
            fn at(&self, offset: Duration) {
                motion::set_test_now(Some(self.0 + offset));
            }
        }
        impl Drop for Clock {
            fn drop(&mut self) {
                motion::set_test_now(None);
            }
        }
        let clock = Clock(std::time::Instant::now());
        clock.at(Duration::ZERO);
        cx.update(|cx| cx.set_reduce_motion(true));
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let spinner = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("permission-mode-menu").is_some(),
                "the chip"
            );
            cx.debug_bounds("composer-mode-spinner").is_some()
        };
        let delay = crate::ui::chat::LOADING_SPINNER_DELAY;
        let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 1);
        chat.update(cx, |this, cx| {
            this.sessions = vec![task.clone()];
            this.set_active_session(
                task.clone(),
                vec![user_item("u1", "hi")],
                HashMap::new(),
                cx,
            );
            // A change to Read only on its way, as a pick sends it; drawn
            // without a request to answer it.
            this.permission_mode = ReadOnly;
            this.mode_saves.insert(
                "s1".into(),
                ModeSave {
                    before: FullAccess,
                    sent: ReadOnly,
                    next: None,
                    epoch: this.host_recovery.epoch,
                    revision: Some(1),
                    reported: false,
                    since: motion::now(),
                },
            );
            assert_eq!(
                mode_button_words(this),
                pending_words(
                    "Permissions: changing to Read only…",
                    "Full access still applies until the change is saved.",
                ),
                "pending at once"
            );
        });
        assert!(!spinner(cx), "no spinner at once");
        clock.at(delay - Duration::from_millis(1));
        assert!(!spinner(cx), "nor just before the moment");
        clock.at(delay);
        assert!(spinner(cx), "a slow change shows it");
        chat.update(cx, |this, cx| {
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 2)), cx);
        });
        assert!(!spinner(cx), "gone once it lands");

        // A step behind the next change keeps that change's start.
        clock.at(delay * 2);
        chat.update(cx, |this, cx| {
            this.set_permission_mode(Auto, cx);
            this.set_permission_mode(FullAccess, cx);
            clock.at(delay * 2 + delay / 2);
            this.land_permission_mode("s1", ReadOnly, Ok(numbered(&task, Auto, 3)), cx);
            assert_eq!(this.mode_saves["s1"].sent, FullAccess, "the next goes");
            assert!(!this.mode_spinner_due(), "not yet");
            clock.at(delay * 3 - Duration::from_millis(1));
            assert!(!this.mode_spinner_due(), "nor just before");
            clock.at(delay * 3);
            assert!(this.mode_spinner_due(), "from the first step's start");
        });
    }

    /// A task page can bring another window's change before its event does.
    /// The chip follows the page at once, since the event, the same as the
    /// row by then, changes nothing; an older page leaves it.
    #[gpui::test]
    fn a_task_page_before_its_event_moves_the_chip(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 3);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let generation = this.selection_generation;
            this.apply_session_list(vec![numbered(&task, FullAccess, 4)], generation, cx);
            assert_eq!(
                this.permission_mode, FullAccess,
                "the chip follows the page"
            );
            this.apply_service_event(numbered_update(&task, FullAccess, 4), cx);
            assert_eq!(this.permission_mode, FullAccess);
            this.apply_session_list(vec![numbered(&task, ReadOnly, 3)], generation, cx);
            assert_eq!(this.permission_mode, FullAccess, "an older page leaves it");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
        });
    }

    /// A mode change's answer brings only its mode to the task's row: a
    /// rename heard between the change's event and its answer stays.
    #[gpui::test]
    fn a_mode_answer_keeps_a_rename_heard_before_it(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), Auto, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.set_permission_mode(ReadOnly, cx);
            this.apply_service_event(numbered_update(&task, ReadOnly, 2), cx);
            let mut renamed = numbered(&task, ReadOnly, 2);
            renamed.title = "Renamed".to_string();
            this.apply_service_event(
                AgentServiceEvent::SessionUpdated {
                    session_id: task.id.clone(),
                    run_id: None,
                    session: renamed,
                },
                cx,
            );
            this.land_permission_mode("s1", Auto, Ok(numbered(&task, ReadOnly, 2)), cx);
            let row = this.sessions.iter().find(|row| row.id == "s1").unwrap();
            assert_eq!(
                (row.title.as_str(), row.permission_mode),
                ("Renamed", ReadOnly)
            );
            assert_eq!(this.permission_mode, ReadOnly);
            assert!(!this.selected_mode_change_pending());
        });
    }

    /// A recovery snapshot showing `session` as the selected task.
    fn recovery_of(session: AgentSessionSummary) -> crate::backend::RecoverySnapshot {
        crate::backend::RecoverySnapshot {
            bootstrap: crate::backend::LocalBootstrap {
                project_root: None,
                recent_roots: Vec::new(),
                latest: None,
                sessions: Vec::new(),
                questions: Vec::new(),
            },
            status: maple_agent::agent::AgentRuntimeStatus {
                running: true,
                project_root: None,
                model: None,
                active_runs: std::collections::HashMap::new(),
            },
            selected: Some(maple_agent::agent::AgentSessionDetail {
                timeline_revision: 1,
                session,
                timeline: Vec::new(),
                mcp_errors: Vec::new(),
                queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                    revision: 1,
                    items: Vec::new(),
                },
            }),
        }
    }

    /// A change sent before a reconnect and answered after the snapshot.
    /// The answer's number may be from the computer as it was, such as
    /// before it was restored from a backup, so it only ends the change:
    /// the chip shows the snapshot's mode, and the computer's next change
    /// lands.
    #[gpui::test]
    fn a_late_answer_from_before_a_reconnect_only_ends_its_change(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 8);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.set_permission_mode(ReadOnly, cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&task, FullAccess, 2)),
                this.selection_generation,
                cx,
            );
            assert_eq!(this.mode_chip().still_applies, Some(FullAccess));
            this.answer_permission_mode(
                "s1",
                FullAccess,
                before,
                Ok(numbered(&task, ReadOnly, 9)),
                cx,
            );
            assert!(!this.selected_mode_change_pending(), "the change has ended");
            assert_eq!(this.permission_mode, FullAccess, "the snapshot's word");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
            this.apply_service_event(numbered_update(&task, Auto, 3), cx);
            assert_eq!(
                this.permission_mode, Auto,
                "the computer's next change lands"
            );
        });
    }

    /// A first message waits for its new task to have the mode its draft
    /// asked for. The answer of the change that gave it can be older than
    /// an event of another window's change since: the task then has that
    /// one, so the change goes again instead of the message going under
    /// it, and the message goes once the task has the mode asked for.
    #[gpui::test]
    fn a_newer_mode_from_elsewhere_keeps_the_first_message_unsent(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.draft = true;
            this.set_draft_mcp_defaults(Vec::new());
            this.permission_mode = ReadOnly;
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);
            let generation = this.selection_generation;
            let created = summary_at("created", "New Task", "/work/alpha");
            this.apply_service_event(numbered_update(&created, FullAccess, 2), cx);
            let epoch = this.host_recovery.epoch;
            this.settle_new_session(
                numbered(&created, ReadOnly, 1),
                Vec::new(),
                generation,
                epoch,
                cx,
            );
            assert!(this.session_setup_pending, "the change goes again");
            assert!(this.pending_first_send.is_some(), "nothing sent");
            assert_eq!(this.selected_session, None);
            assert!(!this.awaiting_first_token);
            this.settle_new_session(
                numbered(&created, ReadOnly, 3),
                Vec::new(),
                generation,
                epoch,
                cx,
            );
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert_eq!(this.permission_mode, ReadOnly);
            assert!(this.awaiting_first_token, "the send was dispatched");
        });
    }

    /// A refused change puts the chip back on the mode its computer last
    /// reported, the newest by number, even when a task list replaced the
    /// task's row with an older one meanwhile; and says why.
    #[gpui::test]
    fn a_refused_change_returns_to_the_hosts_newest_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || {
            crate::ui::task::Failure::Host(crate::backend::HostFailure::new(
                "remote-permissions-unsupported",
                "Update Maple on the remote computer to change permissions from here.",
            ))
        };
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.apply_service_event(numbered_update(&task, Auto, 2), cx);
            this.set_permission_mode(ReadOnly, cx);
            // A page read before the other window's change.
            this.sessions = vec![task.clone()];
            this.land_permission_mode("s1", FullAccess, Err(refusal()), cx);
            assert_eq!(
                this.permission_mode, Auto,
                "the host's mode, not the page's"
            );
            assert_eq!(this.mode_chip().still_applies, None);
            assert!(this.notice.is_some(), "and says why");
        });
    }

    /// The numbers belong to one connection: a recovery takes the
    /// snapshot's mode whatever its number, as from a computer that started
    /// again or was restored, and orders later events from there.
    #[gpui::test]
    fn a_reconnect_starts_the_mode_numbers_over(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 9);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, ReadOnly);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: None,
                        recent_roots: Vec::new(),
                        latest: None,
                        sessions: Vec::new(),
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: true,
                        project_root: None,
                        model: None,
                        active_runs: std::collections::HashMap::new(),
                    },
                    selected: Some(maple_agent::agent::AgentSessionDetail {
                        timeline_revision: 1,
                        session: numbered(&task, FullAccess, 2),
                        timeline: Vec::new(),
                        mcp_errors: Vec::new(),
                        queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                            revision: 1,
                            items: Vec::new(),
                        },
                    }),
                },
                this.selection_generation,
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess, "the snapshot's word");
            this.apply_service_event(numbered_update(&task, Auto, 3), cx);
            assert_eq!(this.permission_mode, Auto, "later changes order from it");
            this.apply_service_event(numbered_update(&task, ReadOnly, 2), cx);
            assert_eq!(this.permission_mode, Auto);
        });
    }

    /// A reply to a request sent before a reconnect, such as a task's state
    /// change, a rename or another window's task action, keeps the task's
    /// mode as the new connection has it: its number is the last
    /// connection's and could outrank the new one's, hiding the changes
    /// numbered between. The new connection's next change still lands.
    #[gpui::test]
    fn a_reply_from_before_a_reconnect_keeps_the_recovered_mode(cx: &mut TestAppContext) {
        use crate::ui::chat::computers::TaskAction;
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 9);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&task, FullAccess, 2)),
                this.selection_generation,
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess);

            this.finish_session_state(
                "s1",
                AgentTaskState::Active,
                before,
                Ok(numbered(&task, ReadOnly, 9)),
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess, "a task state's reply");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));

            let mut renamed = numbered(&task, ReadOnly, 9);
            renamed.title = "Renamed".into();
            let sidebar = this.sidebar.clone();
            this.on_sidebar_event(
                sidebar,
                &SidebarEvent::SessionChanged {
                    session: renamed,
                    epoch: before,
                },
                cx,
            );
            assert_eq!(row_mode(this, "s1"), Some(FullAccess), "a rename's reply");
            // It asks the computer for the task's title, whose word since
            // brings it with the mode the snapshot numbered.
            let mut since = numbered(&task, FullAccess, 2);
            since.title = "Renamed".into();
            let now = this.host_recovery.epoch;
            this.land_reconciled_task("s1", now, Ok(Some(since)), cx);
            let row = this.sessions.iter().find(|row| row.id == "s1").unwrap();
            assert_eq!(
                (row.title.as_str(), row.permission_mode),
                ("Renamed", FullAccess)
            );
            assert_eq!(this.permission_mode, FullAccess);

            this.apply_sidebar_task_action(
                "s1",
                &TaskAction::Rename("Renamed".into()),
                Some(numbered(&task, ReadOnly, 9)),
                before,
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess, "another window's action");

            this.apply_service_event(numbered_update(&task, Auto, 3), cx);
            assert_eq!(this.permission_mode, Auto, "the next change lands");
        });
    }

    /// A sidebar row kept across a reconnect, as a running task's is
    /// across the refresh, loses its mode number with the old connection:
    /// clicked before its fresh page lands, it never outranks the task's
    /// open on the new one, even from a computer whose numbers went back.
    #[gpui::test]
    fn a_row_kept_across_a_reconnect_never_outranks_the_open_after(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let a = numbered(&summary_at("a", "A", &root), FullAccess, 1);
            let b = numbered(&summary_at("b", "B", &root), ReadOnly, 9);
            this.sessions = vec![a.clone(), b.clone()];
            this.set_active_session(a.clone(), Vec::new(), HashMap::new(), cx);
            // B runs, so the sidebar keeps its row through the reconnect.
            this.active_runs.insert("b".into(), "run-b".into());
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.retain_rows_for_test(vec![a.clone(), b.clone()])
            });
            this.sync_sidebar(cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(recovery_of(a.clone()), this.selection_generation, cx);
            this.host_recovery.unavailable = false;
            assert!(
                this.sidebar
                    .read(cx)
                    .navigation_sessions()
                    .iter()
                    .any(|row| row.id == "b"),
                "the sidebar kept B's row"
            );
            // B is clicked before the sidebar's fresh pages land.
            let sidebar = this.sidebar.clone();
            this.on_sidebar_event(sidebar, &SidebarEvent::Select("b".into()), cx);
            // Its open on the new connection.
            let opened = numbered(&b, FullAccess, 2);
            this.upsert_session(opened.clone(), cx);
            this.set_active_session(opened, Vec::new(), HashMap::new(), cx);
            assert_eq!(this.permission_mode, FullAccess);
            assert_eq!(row_mode(this, "b"), Some(FullAccess));
        });
    }

    /// The startup bootstrap starts no numbers over: a mode heard while it
    /// was read stays, so an older summary heard after it, on the same
    /// connection, keeps the newer mode.
    #[gpui::test]
    fn the_startup_bootstrap_keeps_a_mode_heard_meanwhile(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 3);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.apply_service_event(numbered_update(&task, FullAccess, 5), cx);
            let epoch = this.host_recovery.epoch;
            this.apply_bootstrap(
                crate::backend::LocalBootstrap {
                    questions: Vec::new(),
                    project_root: Some(root.clone()),
                    sessions: Vec::new(),
                    recent_roots: Vec::new(),
                    latest: None,
                },
                HashMap::new(),
                epoch,
                cx,
            );
            let generation = this.selection_generation;
            this.apply_session_list(vec![numbered(&task, ReadOnly, 3)], generation, cx);
            assert_eq!(this.permission_mode, FullAccess);
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
        });
    }

    /// A step waiting behind a change when the connection ends is kept,
    /// pending on the chip, and goes once the recovery's snapshot reports
    /// the task's mode, even after the change's own late answer: against
    /// that mode, if it differs; a task that already has it settles on it;
    /// one the snapshot does not report keeps its mode, with a notice.
    #[gpui::test]
    fn a_step_queued_across_a_reconnect_goes_once_the_task_reports_its_mode(
        cx: &mut TestAppContext,
    ) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        for case in ["differs", "already has it", "unreported"] {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.project_root = Some(root.clone());
            });
            chat.update(cx, |this, cx| {
                let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 8);
                this.sessions = vec![task.clone()];
                this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
                let before = this.host_recovery.epoch;
                this.set_permission_mode(ReadOnly, cx);
                this.set_permission_mode(Auto, cx);
                this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
                assert_eq!(this.mode_chip().mode, Auto, "the pick stays shown: {case}");
                assert!(this.mode_chip().still_applies.is_some(), "as pending: {case}");
                // The change's late answer ends it and sends nothing.
                this.answer_permission_mode(
                    "s1",
                    FullAccess,
                    before,
                    Ok(numbered(&task, ReadOnly, 9)),
                    cx,
                );
                assert!(this.mode_saves.is_empty(), "nothing goes yet: {case}");
                assert!(this.selected_mode_change_pending(), "sends wait: {case}");
                assert_eq!(this.mode_chip().mode, Auto, "{case}");
                this.notice = None;
                let (snapshot, generation) = match case {
                    "differs" => (numbered(&task, ReadOnly, 2), this.selection_generation),
                    "already has it" => (numbered(&task, Auto, 2), this.selection_generation),
                    // The snapshot is of another selection, and lists no tasks.
                    _ => (numbered(&task, ReadOnly, 2), this.selection_generation + 1),
                };
                this.apply_recovery_snapshot(recovery_of(snapshot), generation, cx);
                let now = this.host_recovery.epoch;
                match case {
                    "differs" => {
                        let save = &this.mode_saves["s1"];
                        assert_eq!(
                            (save.sent, save.before, save.epoch),
                            (Auto, ReadOnly, now),
                            "the step goes against the reported mode"
                        );
                        assert_eq!(this.mode_chip().mode, Auto);
                        this.land_permission_mode("s1", ReadOnly, Ok(numbered(&task, Auto, 3)), cx);
                        assert_eq!(this.mode_chip().still_applies, None, "it lands");
                        assert_eq!(this.permission_mode, Auto);
                    }
                    "already has it" => {
                        assert!(this.mode_saves.is_empty(), "nothing to send");
                        assert_eq!(this.mode_chip().still_applies, None);
                        assert_eq!(this.permission_mode, Auto);
                    }
                    _ => {
                        assert!(this.mode_saves.is_empty(), "nothing sent");
                        assert_eq!(
                            this.notice.as_ref().map(UiText::resolve).as_deref(),
                            Some(
                                "Could not change the mode: the connection dropped before the change was sent. Pick it again."
                            ),
                            "the drop is said"
                        );
                        assert_eq!(this.permission_mode, FullAccess, "no less than may apply");
                    }
                }
                assert!(this.carried_picks.is_empty(), "{case}");
                if case != "differs" {
                    assert!(!this.selected_mode_change_pending(), "{case}");
                }
            });
        }
    }

    /// After a reconnect a pick goes on its own, never behind a change sent
    /// before: picking Auto and then Read only, the mode that change asked
    /// for, still sends Read only, and the late answer changes nothing.
    #[gpui::test]
    fn a_pick_after_a_reconnect_is_not_taken_for_a_change_sent_before(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 8);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.set_permission_mode(ReadOnly, cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&task, FullAccess, 2)),
                this.selection_generation,
                cx,
            );
            let now = this.host_recovery.epoch;
            this.set_permission_mode(Auto, cx);
            assert_eq!(
                (this.mode_saves["s1"].sent, this.mode_saves["s1"].epoch),
                (Auto, now),
                "the pick goes now"
            );
            this.set_permission_mode(ReadOnly, cx);
            assert_eq!(
                this.mode_saves["s1"].next,
                Some(ReadOnly),
                "and the next waits"
            );
            this.answer_permission_mode(
                "s1",
                FullAccess,
                before,
                Ok(numbered(&task, ReadOnly, 9)),
                cx,
            );
            assert_eq!(
                this.mode_saves["s1"].sent, Auto,
                "the late answer ends nothing"
            );
            this.answer_permission_mode("s1", FullAccess, now, Ok(numbered(&task, Auto, 3)), cx);
            assert_eq!(this.mode_saves["s1"].sent, ReadOnly, "the restriction goes");
            assert_eq!(this.mode_chip().mode, ReadOnly);
        });
    }

    /// A message whose files upload while its task's mode changes goes
    /// under the mode it was sent in, or one this window picked since. A
    /// first message passed its setup in Read only; another window's Full
    /// access lands while its file uploads, so it stays unsent and is kept
    /// with its file. A message whose task changes here while its file
    /// uploads goes once the change lands.
    #[gpui::test]
    fn a_mode_from_elsewhere_while_files_upload_keeps_the_message(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            let task = numbered(&summary_at("s1", "Task", "/work"), ReadOnly, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let prepare = |this: &mut ChatScreen, id: &str, cx: &mut Context<ChatScreen>| {
                let drafts = vec![DraftAttachment::for_test(1, "report.zip", true)];
                let mode = this.host_permission_mode("s1");
                let (fence, progress) = this.begin_uploads(id, "s1", &drafts, mode, cx);
                drop(progress);
                let mut preview =
                    sending::SendPreview::new(Some("s1".into()), "read this", &drafts).uploading();
                preview.prepare(uploads::PreparedSend {
                    request: AgentSendMessageRequest {
                        session_id: "s1".into(),
                        text: "read this".into(),
                        model: None,
                        context_limit: None,
                        vision_capable: false,
                        steer: false,
                        queue_id: None,
                        attachments: vec!["file-1".into()],
                    },
                    send: UnresolvedSend {
                        backend: this.backend.clone(),
                        outcome: None,
                        session: "s1".into(),
                        text: "read this".into(),
                        attachments: drafts,
                        from_composer: true,
                    },
                    fence: fence.clone(),
                });
                this.sending_previews.insert(id.into(), preview);
                fence
            };
            let first = prepare(this, "first", cx);
            this.apply_service_event(numbered_update(&task, FullAccess, 2), cx);
            this.dispatch_prepared_uploads(cx);
            assert!(!first.handed_off(), "not sent under another window's mode");
            assert_eq!(
                this.unresolved_sends
                    .get("first")
                    .map(|send| send.attachments.len()),
                Some(1),
                "kept, with its file"
            );

            let second = prepare(this, "second", cx);
            this.set_permission_mode(ReadOnly, cx);
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 3)), cx);
            assert!(second.handed_off(), "this window's own pick sends it");
        });
    }

    /// A reloaded transcript, as Jump to latest or an automatic catch-up
    /// brings, comes with its task's summary: a newer mode there moves the
    /// chip and the row, as any summary's does, and an older one leaves
    /// them.
    #[gpui::test]
    fn a_reloaded_transcript_brings_its_tasks_newer_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 3);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let epoch = this.host_recovery.epoch;
            this.apply_reloaded_snapshot(
                numbered(&task, FullAccess, 4),
                Vec::new(),
                HashMap::new(),
                epoch,
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess, "the chip follows it");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
            this.apply_reloaded_snapshot(
                numbered(&task, ReadOnly, 3),
                Vec::new(),
                HashMap::new(),
                epoch,
                cx,
            );
            assert_eq!(this.permission_mode, FullAccess, "an older one leaves it");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
        });
    }

    /// A message with files is prepared for `session` as `send_to_session`
    /// prepares one, under the task's mode as this window knows it.
    fn prepare_upload(
        this: &mut ChatScreen,
        id: &str,
        session: &str,
        cx: &mut Context<ChatScreen>,
    ) -> uploads::UploadFence {
        let drafts = vec![DraftAttachment::for_test(1, "report.zip", true)];
        let mode = this.host_permission_mode(session);
        let (fence, progress) = this.begin_uploads(id, session, &drafts, mode, cx);
        drop(progress);
        let mut preview =
            sending::SendPreview::new(Some(session.into()), "read this", &drafts).uploading();
        preview.prepare(uploads::PreparedSend {
            request: AgentSendMessageRequest {
                session_id: session.into(),
                text: "read this".into(),
                model: None,
                context_limit: None,
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: vec!["file-1".into()],
            },
            send: UnresolvedSend {
                backend: this.backend.clone(),
                outcome: None,
                session: session.into(),
                text: "read this".into(),
                attachments: drafts,
                from_composer: true,
            },
            fence: fence.clone(),
        });
        this.sending_previews.insert(id.into(), preview);
        fence
    }

    /// Files uploading across a reconnect, from a computer that numbers
    /// its modes, go only under a mode it has numbered since. The selected
    /// task's recovery reported its mode, so its message goes; a background
    /// task's row, kept from before the reconnect as a running task's is,
    /// says nothing of its mode now, so its message stays unsent with its
    /// file, saying the mode could not be confirmed, not that it changed.
    #[gpui::test]
    fn files_uploading_across_a_reconnect_wait_for_their_tasks_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.booting = false;
            let a = numbered(&summary_at("s1", "A", "/work"), FullAccess, 1);
            let b = numbered(&summary_at("b", "B", "/work"), ReadOnly, 1);
            this.sessions = vec![a.clone(), b.clone()];
            this.set_active_session(a.clone(), Vec::new(), HashMap::new(), cx);
            let for_a = prepare_upload(this, "for-a", "s1", cx);
            let for_b = prepare_upload(this, "for-b", "b", cx);
            // B runs, so the sidebar keeps its row through the reconnect.
            this.active_runs.insert("b".into(), "run-b".into());
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.retain_rows_for_test(vec![a.clone(), b.clone()])
            });
            this.sync_sidebar(cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&a, FullAccess, 2)),
                this.selection_generation,
                cx,
            );
            this.host_recovery.unavailable = false;
            // A click on a task takes the sidebar's rows, B's kept one too.
            let rows = this.sidebar.read(cx).navigation_sessions();
            let epoch = this.host_recovery.epoch;
            this.adopt_sessions(rows, epoch, cx);
            assert_eq!(row_mode(this, "b"), Some(ReadOnly), "B's row from before");
            this.dispatch_prepared_uploads(cx);
            assert!(for_a.handed_off(), "the recovered task's message goes");
            assert!(!for_b.handed_off(), "not under a mode from before");
            assert_eq!(
                this.unresolved_sends
                    .get("for-b")
                    .map(|send| send.attachments.len()),
                Some(1),
                "kept, with its file"
            );
            assert_eq!(
                unsent_because(this, "for-b").as_deref(),
                Some("Could not confirm the task's mode after reconnecting. No message was sent."),
            );
        });
    }

    /// Why a message kept unsent was not sent, as its receipt holds it.
    fn unsent_because(this: &ChatScreen, id: &str) -> Option<String> {
        match this.unresolved_sends.get(id)?.outcome.as_ref()? {
            crate::host::receipts::Outcome::Finished(Err(raw)) => Some(raw.clone()),
            _ => None,
        }
    }

    /// Files uploading across a reconnect go once the recovery reports
    /// their task in the mode they were sent in, from a computer that
    /// numbers its modes or one that does not, as Agent 0.0.29 and earlier;
    /// a mode that changed meanwhile keeps the message unsent, saying so,
    /// and so does a task the recovery does not report, saying the mode
    /// could not be confirmed.
    #[gpui::test]
    fn files_across_a_reconnect_go_under_the_recovered_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let changed = "The task's mode changed while its files uploaded. No message was sent.";
        let unconfirmed =
            "Could not confirm the task's mode after reconnecting. No message was sent.";
        for numbers in [false, true] {
            for (recovered, unsent) in [
                (Some(ReadOnly), None),
                (Some(FullAccess), Some(changed)),
                (None, Some(unconfirmed)),
            ] {
                let case = format!("numbered {numbers}, recovered in {recovered:?}");
                let chat = screen(cx);
                chat.update(cx, |this, cx| {
                    this.booting = false;
                    let number = |task: AgentSessionSummary, mode, revision| {
                        if numbers {
                            numbered(&task, mode, revision)
                        } else {
                            let mut task = task;
                            task.permission_mode = mode;
                            task
                        }
                    };
                    let a = number(summary_at("s1", "A", "/work"), FullAccess, 1);
                    let b = number(summary_at("b", "B", "/work"), ReadOnly, 1);
                    this.sessions = vec![a.clone(), b.clone()];
                    this.set_active_session(a.clone(), Vec::new(), HashMap::new(), cx);
                    let for_b = prepare_upload(this, "for-b", "b", cx);
                    this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
                    let mut recovery = recovery_of(number(a.clone(), FullAccess, 2));
                    recovery.bootstrap.sessions = std::iter::once(number(a.clone(), FullAccess, 2))
                        .chain(recovered.map(|mode| number(b.clone(), mode, 2)))
                        .collect();
                    this.apply_recovery_snapshot(recovery, this.selection_generation, cx);
                    this.host_recovery.unavailable = false;
                    this.dispatch_prepared_uploads(cx);
                    assert_eq!(for_b.handed_off(), unsent.is_none(), "{case}");
                    assert_eq!(unsent_because(this, "for-b").as_deref(), unsent, "{case}");
                });
            }
        }
    }

    /// A skill invoked before a reconnect and loaded after it goes only
    /// once the computer has reported its task's mode since, if it numbers
    /// them; otherwise its command comes back, saying the mode could not be
    /// confirmed. From a computer without the numbers, the recovered row's
    /// mode decides.
    #[gpui::test]
    fn a_skill_across_a_reconnect_waits_for_its_tasks_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        for numbers in [true, false] {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.project_root = Some(root.clone());
            });
            chat.update(cx, |this, cx| {
                this.booting = false;
                let mut a = summary_at("s1", "A", &root);
                a.permission_mode = FullAccess;
                let mut b = summary_at("b", "B", &root);
                b.permission_mode = ReadOnly;
                if numbers {
                    a = numbered(&a, FullAccess, 1);
                    b = numbered(&b, ReadOnly, 1);
                }
                this.sessions = vec![a.clone(), b.clone()];
                this.set_active_session(a.clone(), Vec::new(), HashMap::new(), cx);
                let invoked = this.sent_mode("b");
                this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
                // The recovery reports A; B's row is listed again only by
                // the computer without the numbers.
                let recovery = if numbers {
                    recovery_of(numbered(&a, FullAccess, 2))
                } else {
                    let mut recovery = recovery_of(a.clone());
                    recovery.bootstrap.sessions = vec![a.clone(), b.clone()];
                    recovery
                };
                this.apply_recovery_snapshot(recovery, this.selection_generation, cx);
                this.host_recovery.unavailable = false;
                this.notice = None;
                this.send_resolved_skill("b", "/review changes", "expanded".into(), invoked, cx);
                let notice = this.notice.as_ref().map(UiText::resolve);
                if numbers {
                    assert!(this.sending_previews.is_empty(), "not sent");
                    assert!(
                        notice.as_deref().is_some_and(|notice| notice
                            .starts_with("Skill not sent: could not confirm the task's mode")),
                        "{notice:?}"
                    );
                } else {
                    assert_eq!(this.sending_previews.len(), 1, "sent under its mode");
                }
            });
        }
    }

    /// A summary from before a reconnect, of a task this window has heard
    /// no mode of since, such as the bootstrap's last task when the
    /// connection was replaced while it was read, gives it no mode of its
    /// own: the chip shows no less than the computer may allow until the
    /// computer reports the task.
    #[gpui::test]
    fn a_summary_from_before_a_reconnect_shows_no_less_than_may_apply(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = false;
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 9);
            let before = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            let latest = recovery_of(task.clone()).selected;
            this.apply_bootstrap(
                crate::backend::LocalBootstrap {
                    questions: Vec::new(),
                    project_root: Some(root.clone()),
                    sessions: vec![task.clone()],
                    recent_roots: Vec::new(),
                    latest,
                },
                HashMap::new(),
                before,
                cx,
            );
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert_eq!(this.permission_mode, FullAccess, "no less than may apply");
            assert_eq!(row_mode(this, "s1"), Some(FullAccess));
            this.apply_service_event(numbered_update(&task, ReadOnly, 1), cx);
            assert_eq!(this.permission_mode, ReadOnly, "the computer's word since");
        });
    }

    /// A first message whose task was created before a reconnect waits for
    /// a mode the computer reports since: the draft's mode goes again, even
    /// when the create's answer had it, and the message goes once that
    /// change answers.
    #[gpui::test]
    fn a_first_message_across_a_reconnect_waits_for_its_tasks_mode(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::FullAccess;
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.draft = true;
            this.set_draft_mcp_defaults(Vec::new());
            this.permission_mode = FullAccess;
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);
            let created = summary_at("created", "New Task", "/work/alpha");
            let before = this.host_recovery.epoch;
            // As the create took it, before the reconnect.
            let generation = this.selection_generation;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.host_recovery.unavailable = false;
            this.settle_new_session(
                numbered(&created, FullAccess, 1),
                Vec::new(),
                generation,
                before,
                cx,
            );
            assert!(this.session_setup_pending, "the draft's mode goes again");
            assert!(this.pending_first_send.is_some(), "nothing sent");
            assert_eq!(this.selected_session, None);
            assert!(!this.awaiting_first_token);
            let now = this.host_recovery.epoch;
            this.settle_new_session(
                numbered(&created, FullAccess, 2),
                Vec::new(),
                generation,
                now,
                cx,
            );
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert!(this.awaiting_first_token, "the send was dispatched");
        });
    }

    /// A skill goes under the mode its task had when it was invoked: one
    /// heard while it expanded, such as another window's, keeps it unsent,
    /// with the command back in the composer and why; with the mode as it
    /// was, it goes.
    #[gpui::test]
    fn a_skill_goes_only_under_the_mode_it_was_invoked_in(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            this.booting = false;
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let invoked = this.sent_mode("s1");
            this.apply_service_event(numbered_update(&task, FullAccess, 2), cx);
            this.send_resolved_skill("s1", "/review changes", "expanded".into(), invoked, cx);
            assert!(this.sending_previews.is_empty(), "not sent");
            assert_eq!(this.composer_text(cx).as_deref(), Some("/review changes"));
            assert!(
                this.notice
                    .as_ref()
                    .unwrap()
                    .resolve()
                    .starts_with("Skill not sent: the task's mode changed")
            );
            let invoked = this.sent_mode("s1");
            this.send_resolved_skill("s1", "/review changes", "expanded".into(), invoked, cx);
            assert_eq!(this.sending_previews.len(), 1, "sent under its mode");
        });
    }

    /// A task action's result from before a reconnect, such as an archive
    /// the recovery's snapshot does not show, neither moves the task nor
    /// leaves it: the snapshot and the events since are the computer's word
    /// on its state. The same result on this connection does both.
    #[gpui::test]
    fn an_archive_from_before_a_reconnect_leaves_the_task_open(cx: &mut TestAppContext) {
        use crate::ui::chat::computers::TaskAction;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(
                &summary_at("s1", "Task", &root),
                AgentPermissionMode::Auto,
                1,
            );
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(recovery_of(task.clone()), this.selection_generation, cx);
            let mut archived = task.clone();
            archived.state = AgentTaskState::Archived;
            this.finish_session_state(
                "s1",
                AgentTaskState::Archived,
                before,
                Ok(archived.clone()),
                cx,
            );
            this.apply_sidebar_task_action(
                "s1",
                &TaskAction::SetState(AgentTaskState::Archived),
                Some(archived.clone()),
                before,
                cx,
            );
            assert_eq!(this.selected_session.as_deref(), Some("s1"), "still open");
            let state = |this: &ChatScreen| {
                this.sessions
                    .iter()
                    .find(|row| row.id == "s1")
                    .map(|row| row.state)
            };
            assert_eq!(state(this), Some(AgentTaskState::Active));
            let now = this.host_recovery.epoch;
            this.finish_session_state("s1", AgentTaskState::Archived, now, Ok(archived), cx);
            assert_eq!(state(this), Some(AgentTaskState::Archived));
            assert_ne!(this.selected_session.as_deref(), Some("s1"), "it leaves");
        });
    }

    /// The open permissions menu says what holds while a change is on its
    /// way, as the chip's tooltip does, rather than what the mode picked
    /// means; once the change lands, it says that.
    #[gpui::test]
    fn the_open_permissions_menu_says_what_holds_while_a_change_is_on_its_way(
        cx: &mut TestAppContext,
    ) {
        use gpui::Element as _;
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let note = |this: &ChatScreen| {
            let mut node = gpui::accesskit::Node::new(gpui::Role::Label);
            this.permissions_note().write_a11y_info(&mut node);
            node.value().unwrap_or_default().replace('\u{a0}', " ")
        };
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.set_permission_mode(ReadOnly, cx);
            assert_eq!(
                note(this),
                "Full access still applies until the change is saved."
            );
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 2)), cx);
            assert_eq!(
                note(this),
                "Reads and builds run. Maple asks before anything else."
            );
        });
    }

    /// A refusal of a change sent before a reconnect is news only while
    /// that change is still the one on its way: once a pick since has
    /// replaced it, it says nothing over that pick's answer to come.
    #[gpui::test]
    fn a_late_refusal_says_nothing_of_a_pick_since(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let refusal = || crate::ui::task::Failure::Local("chat-mode-failed", "lost");
        chat.update(cx, |this, cx| {
            let task = numbered(&summary_at("s1", "Task", &root), FullAccess, 8);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.set_permission_mode(ReadOnly, cx);
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(
                recovery_of(numbered(&task, FullAccess, 2)),
                this.selection_generation,
                cx,
            );
            this.set_permission_mode(Auto, cx);
            this.notice = None;
            this.answer_permission_mode("s1", FullAccess, before, Err(refusal()), cx);
            assert!(this.notice.is_none(), "a pick since replaced it");
            assert_eq!(this.mode_saves["s1"].sent, Auto, "and stays on its way");
            // Without a pick since, the refusal ends its change and says why.
            this.mode_saves.clear();
            this.set_permission_mode(ReadOnly, cx);
            let pick = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.answer_permission_mode("s1", FullAccess, pick, Err(refusal()), cx);
            assert!(this.notice.is_some());
            assert!(!this.selected_mode_change_pending());
        });
    }

    /// A task page after a refresh's first ones, such as one loaded next,
    /// can number the selected task's mode later than the chip has heard:
    /// the chip follows it, not only the sidebar's row, and an older page
    /// leaves it.
    #[gpui::test]
    fn a_later_page_moves_the_selected_tasks_chip(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 3);
        let page_row = |mode: &str, revision| maple_agent::store::TaskSummary {
            uuid: "s1".into(),
            title: "Task".into(),
            project_root: root.clone(),
            project_display_name: None,
            state: "active".into(),
            kind: "desktop".into(),
            pinned_ms: None,
            web_enabled: false,
            permission_mode: Some(mode.into()),
            permission_mode_revision: Some(revision),
            model: None,
            thinking_level: None,
            message_count: 1,
            created_ms: 0,
            updated_ms: 1,
            truncated: false,
        };
        let (sidebar, epoch) = chat.update(cx, |this, cx| {
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            this.sync_sidebar(cx);
            (this.sidebar.clone(), this.host_recovery.epoch)
        });
        for (row, shown) in [
            (page_row("fullAccess", 4), FullAccess),
            (page_row("readOnly", 3), FullAccess),
        ] {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.take_active_page_for_test(vec![row], epoch, cx)
            });
            chat.read_with(cx, |this, _| {
                assert_eq!(this.permission_mode, shown);
                assert_eq!(row_mode(this, "s1"), Some(shown));
            });
        }
    }

    /// A task page's row with the given mode and number, for `id` under
    /// `root`, in `state`.
    fn page_row_of(
        id: &str,
        root: &str,
        state: &str,
        mode: &str,
        revision: u64,
    ) -> maple_agent::store::TaskSummary {
        maple_agent::store::TaskSummary {
            uuid: id.into(),
            title: "Task".into(),
            project_root: root.into(),
            project_display_name: None,
            state: state.into(),
            kind: "desktop".into(),
            pinned_ms: None,
            web_enabled: false,
            permission_mode: Some(mode.into()),
            permission_mode_revision: Some(revision),
            model: None,
            thinking_level: None,
            message_count: 1,
            created_ms: 0,
            updated_ms: 1,
            truncated: false,
        }
    }

    /// Every row a task page numbers on this connection reaches the
    /// screen, not only the selected task's, and so does every row of this
    /// computer's grouped pages: a message waiting on its files for a task
    /// not on screen goes only under that task's mode as its computer last
    /// reported it, so a later page's newer mode keeps it unsent.
    #[gpui::test]
    fn a_page_row_reaches_files_waiting_for_a_task_not_shown(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        for grouped in [false, true] {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.project_root = Some(root.clone());
            });
            let a = numbered(&summary_at("a", "A", &root), ReadOnly, 1);
            let b = numbered(&summary_at("b", "B", &root), ReadOnly, 1);
            let (sidebar, epoch, upload) = chat.update(cx, |this, cx| {
                this.booting = false;
                this.sessions = vec![a.clone(), b.clone()];
                this.set_active_session(a.clone(), Vec::new(), HashMap::new(), cx);
                let upload = prepare_upload(this, "for-a", "a", cx);
                this.set_active_session(b.clone(), Vec::new(), HashMap::new(), cx);
                this.sync_sidebar(cx);
                (this.sidebar.clone(), this.host_recovery.epoch, upload)
            });
            let row = page_row_of("a", &root, "active", "fullAccess", 2);
            sidebar.update(cx, |sidebar, cx| {
                if grouped {
                    sidebar.take_own_group_page_for_test(vec![row], epoch, cx);
                } else {
                    sidebar.take_active_page_for_test(vec![row], epoch, cx);
                }
            });
            chat.update(cx, |this, cx| {
                assert_eq!(this.selected_session.as_deref(), Some("b"));
                assert_eq!(
                    this.host_permission_mode("a"),
                    Some(FullAccess),
                    "grouped: {grouped}"
                );
                this.dispatch_prepared_uploads(cx);
                assert!(
                    !upload.handed_off(),
                    "not under a mode its task no longer has (grouped: {grouped})"
                );
            });
        }
    }

    /// A report of a task's mode alone, such as a later page's row or a
    /// change's answer, gives the task's row its mode and nothing more: a
    /// task a page shows settled stays settled, and one deleted while the
    /// answer was on its way stays deleted.
    #[gpui::test]
    fn a_mode_alone_moves_no_task_and_brings_none_back(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{Auto, FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        let task = numbered(&summary_at("s1", "Task", &root), Auto, 1);
        let (sidebar, epoch) = chat.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.sessions = vec![task.clone()];
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.retain_rows_for_test(vec![task.clone()])
            });
            (this.sidebar.clone(), this.host_recovery.epoch)
        });
        let settled = page_row_of("s1", &root, "settled", "fullAccess", 2);
        sidebar.update(cx, |sidebar, cx| {
            sidebar.take_active_page_for_test(vec![settled], epoch, cx)
        });
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            assert_eq!(
                row_mode(this, "s1"),
                Some(FullAccess),
                "the row takes the mode"
            );
            let state = this
                .sidebar
                .read(cx)
                .navigation_sessions()
                .into_iter()
                .find(|row| row.id == "s1")
                .map(|row| row.state);
            assert_eq!(
                state,
                Some(AgentTaskState::Settled),
                "and stays where the page put it"
            );

            // A change goes out, and the task is deleted before it answers.
            this.set_active_session(
                numbered(&task, FullAccess, 2),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            this.set_permission_mode(ReadOnly, cx);
            this.remove_session("s1", cx);
            this.land_permission_mode("s1", FullAccess, Ok(numbered(&task, ReadOnly, 3)), cx);
            assert!(
                this.sessions.iter().all(|row| row.id != "s1"),
                "the answer brings no deleted task back"
            );
        });
    }

    /// A delete's answer from before a reconnect removes nothing by
    /// itself, here or from another window: the computer may list the task
    /// again since, as one restored from a backup does, so the window asks
    /// it, and the task goes only once the computer no longer has it.
    #[gpui::test]
    fn a_delete_from_before_a_reconnect_asks_before_the_task_goes(cx: &mut TestAppContext) {
        use crate::ui::chat::computers::TaskAction;
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let task = numbered(
                &summary_at("s1", "Task", &root),
                AgentPermissionMode::Auto,
                1,
            );
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            this.apply_recovery_snapshot(recovery_of(task.clone()), this.selection_generation, cx);
            let listed = |this: &ChatScreen| this.sessions.iter().any(|row| row.id == "s1");
            this.task_deleted("s1", before, cx);
            this.apply_sidebar_task_action("s1", &TaskAction::Delete, None, before, cx);
            assert!(listed(this), "the snapshot lists it");
            assert_eq!(this.selected_session.as_deref(), Some("s1"), "still open");
            let now = this.host_recovery.epoch;
            this.land_reconciled_task("s1", before, Ok(None), cx);
            assert!(
                listed(this),
                "an answer from before the reconnect says nothing"
            );
            this.land_reconciled_task("s1", now, Ok(Some(task.clone())), cx);
            assert!(listed(this), "the computer still has it");
            this.land_reconciled_task("s1", now, Ok(None), cx);
            assert!(!listed(this), "and once it has not, it goes");
        });
    }

    /// A task action's answer from before a reconnect brings no title: a
    /// late archive's would put back a title the snapshot since replaced. A
    /// rename's may be newer than the snapshot, so the window asks the
    /// computer for the task's title, which the row then takes.
    #[gpui::test]
    fn a_title_from_before_a_reconnect_waits_for_the_computers_word(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            let draft = numbered(
                &summary_at("s1", "Draft", &root),
                AgentPermissionMode::Auto,
                1,
            );
            this.sessions = vec![draft.clone()];
            this.set_active_session(draft.clone(), Vec::new(), HashMap::new(), cx);
            let before = this.host_recovery.epoch;
            this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
            let mut recovered = draft.clone();
            recovered.title = "Final".into();
            this.apply_recovery_snapshot(
                recovery_of(recovered.clone()),
                this.selection_generation,
                cx,
            );
            let title = |this: &ChatScreen| {
                this.sessions
                    .iter()
                    .find(|row| row.id == "s1")
                    .map(|row| row.title.clone())
            };
            assert_eq!(title(this).as_deref(), Some("Final"));
            let mut archived = draft.clone();
            archived.state = AgentTaskState::Archived;
            this.finish_session_state("s1", AgentTaskState::Archived, before, Ok(archived), cx);
            assert_eq!(
                title(this).as_deref(),
                Some("Final"),
                "an archive's title is old"
            );
            let mut renamed = draft.clone();
            renamed.title = "Renamed".into();
            let sidebar = this.sidebar.clone();
            this.on_sidebar_event(
                sidebar,
                &SidebarEvent::SessionChanged {
                    session: renamed.clone(),
                    epoch: before,
                },
                cx,
            );
            assert_eq!(
                title(this).as_deref(),
                Some("Final"),
                "the computer is asked"
            );
            let now = this.host_recovery.epoch;
            this.land_reconciled_task("s1", now, Ok(Some(renamed)), cx);
            assert_eq!(title(this).as_deref(), Some("Renamed"), "its word since");
        });
    }

    /// A skill goes only under its task's mode as invoked: a change heard
    /// while it expands keeps it unsent even when another puts the task
    /// back on that mode before it lands, since a turn could have started
    /// under the one between. From a host that numbers its changes, any
    /// change heard since counts.
    #[gpui::test]
    fn a_skill_stays_unsent_after_a_change_and_back(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            this.booting = false;
            let task = numbered(&summary_at("s1", "Task", &root), ReadOnly, 1);
            this.sessions = vec![task.clone()];
            this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
            let invoked = this.sent_mode("s1");
            this.apply_service_event(numbered_update(&task, FullAccess, 2), cx);
            this.apply_service_event(numbered_update(&task, ReadOnly, 3), cx);
            this.send_resolved_skill("s1", "/review changes", "expanded".into(), invoked, cx);
            assert!(this.sending_previews.is_empty(), "not sent");
            assert_eq!(this.composer_text(cx).as_deref(), Some("/review changes"));
            assert!(
                this.notice
                    .as_ref()
                    .unwrap()
                    .resolve()
                    .starts_with("Skill not sent: the task's mode changed")
            );
        });
    }

    /// A skill's files go only under the mode it was invoked in: a pick
    /// made here while they upload, which a message's files follow, keeps
    /// the skill unsent, from a host that numbers its changes or not, and
    /// so does a change and back heard meanwhile, with its command and its
    /// files back in the composer and why, as when a change is heard while
    /// it loads.
    #[gpui::test]
    fn a_skills_files_never_follow_a_pick_made_while_they_upload(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentPermissionMode::{FullAccess, ReadOnly};
        let root = absolute_fixture_root("work");
        for case in ["picked here", "picked here, unnumbered", "changed and back"] {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.project_root = Some(root.clone());
            });
            chat.update(cx, |this, cx| {
                this.booting = false;
                let mut task = summary_at("s1", "Task", &root);
                task.permission_mode = ReadOnly;
                if case != "picked here, unnumbered" {
                    task = numbered(&task, ReadOnly, 1);
                }
                this.sessions = vec![task.clone()];
                this.set_active_session(task.clone(), Vec::new(), HashMap::new(), cx);
                let drafts = vec![DraftAttachment::for_test(1, "report.zip", true)];
                this.draft_attachments = drafts.clone();
                let invoked = this.sent_mode("s1");
                this.send_resolved_skill("s1", "/review changes", "expanded".into(), invoked, cx);
                let id = this
                    .attachment_uploads
                    .keys()
                    .next()
                    .cloned()
                    .expect("its files upload");
                if case == "changed and back" {
                    this.apply_service_event(numbered_update(&task, FullAccess, 2), cx);
                    this.apply_service_event(numbered_update(&task, ReadOnly, 3), cx);
                } else {
                    // Full access is picked here while they upload.
                    this.set_permission_mode(FullAccess, cx);
                }
                let fence = this.attachment_uploads[&id].fence.clone();
                this.sending_previews
                    .get_mut(&id)
                    .unwrap()
                    .prepare(uploads::PreparedSend {
                        request: AgentSendMessageRequest {
                            session_id: "s1".into(),
                            text: "expanded".into(),
                            model: None,
                            context_limit: None,
                            vision_capable: false,
                            steer: false,
                            queue_id: None,
                            attachments: vec!["file-1".into()],
                        },
                        send: UnresolvedSend {
                            backend: this.backend.clone(),
                            outcome: None,
                            session: "s1".into(),
                            text: "expanded".into(),
                            attachments: drafts,
                            from_composer: true,
                        },
                        fence: fence.clone(),
                    });
                match case {
                    "picked here" => {
                        let answer = numbered(&task, FullAccess, 2);
                        this.land_permission_mode("s1", ReadOnly, Ok(answer), cx);
                    }
                    "picked here, unnumbered" => {
                        let mut answer = task.clone();
                        answer.permission_mode = FullAccess;
                        this.land_permission_mode("s1", ReadOnly, Ok(answer), cx);
                    }
                    _ => this.dispatch_prepared_uploads(cx),
                }
                assert!(
                    !fence.handed_off(),
                    "not under a mode it was not invoked in: {case}"
                );
                assert_eq!(
                    this.composer_text(cx).as_deref(),
                    Some("/review changes"),
                    "{case}"
                );
                assert_eq!(
                    this.draft_attachments.len(),
                    1,
                    "its files come back: {case}"
                );
                assert!(
                    this.notice
                        .as_ref()
                        .unwrap()
                        .resolve()
                        .starts_with("Skill not sent: the task's mode changed"),
                    "{case}"
                );
            });
        }
    }

    /// A reconnect drops what the last connection was loading, but the user
    /// stays where they were: a task created for the draft they stayed on
    /// still opens once it is subscribed, and its message goes, instead of
    /// the task being deleted as one created for a draft the user left.
    /// Opening something else since still leaves it.
    #[gpui::test]
    fn a_task_created_across_a_reconnect_opens_for_the_draft_left_open(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        for navigated in [false, true] {
            screen.update(cx, |this, cx| {
                this.booting = false;
                this.host_recovery.unavailable = false;
                this.selected_session = None;
                this.project_root = Some("/work/alpha".to_string());
                this.draft = true;
                this.set_draft_mcp_defaults(Vec::new());
                this.send_text("hello".to_string(), cx);
                assert!(this.session_setup_pending);
                // As the create took them.
                let generation = this.selection_generation;
                let intent = this.backend.next_subscription_intent();
                let epoch = this.host_recovery.epoch;
                this.apply_service_event(AgentServiceEvent::HostReconnecting, cx);
                this.apply_service_event(AgentServiceEvent::HostReconnected, cx);
                if navigated {
                    this.begin_navigation();
                }
                let created = summary_at("created", "New Task", "/work/alpha");
                this.subscribe_new_session(created.clone(), generation, intent, epoch, cx);
                assert_eq!(
                    this.pending_first_send.is_some(),
                    !navigated,
                    "its message waits for it unless the user left"
                );
                this.finish_new_session(created, generation, cx);
                assert_eq!(
                    this.selected_session.as_deref() == Some("created"),
                    !navigated,
                    "it opens for the draft left open"
                );
                this.session_setup_pending = false;
                this.pending_first_send = None;
            });
        }
    }

    /// The text typed into the draft stays in the composer until the send
    /// goes out. While the create is in flight the composer shows it as
    /// waiting, the Send button and Enter keep the text; a failed create
    /// leaves it there and in the history; a create that lands sends what
    /// the composer shows; one that lands after the user opened another
    /// task sends nothing, gives the text back, and discards the task.
    /// Before, the Send button cleared the text ahead of the pending
    /// check, and a stale or failed create dropped it.
    #[gpui::test]
    fn test_the_composer_keeps_the_text_until_the_first_send_goes_out(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        let composer = chat.update(cx, |this, _| this.composer.clone().unwrap());
        let pending = |text: &str| {
            Some(FirstSend::Message {
                text: text.to_string(),
                steer: false,
            })
        };

        // A create in flight for "hello".
        chat.update(cx, |this, cx| {
            composer.update(cx, |input, cx| input.set_text("hello", cx));
            this.session_setup_pending = true;
            this.pending_first_send = pending("hello");
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("composer-status").is_some(),
            "the composer shows the create in progress"
        );
        press(cx, "send-message");
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "hello",
            "the Send button keeps the text while the create is pending"
        );
        chat.update(cx, |this, cx| {
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);
            assert_eq!(this.pending_first_send, pending("hello"));
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("hello"),
                "Enter keeps it too"
            );

            // The create fails: the text stays, and the history has it.
            this.fail_new_session("no runtime".into(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some("hello"));
            assert!(this.prompt_history.contains(&"hello".to_string()));
            assert!(this.draft);
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("composer-status").is_none(),
            "the composer is live again"
        );

        // The user edits while the next create is in flight; when it
        // lands, what the composer shows goes out and the composer clears.
        chat.update(cx, |this, cx| {
            this.session_setup_pending = true;
            this.pending_first_send = pending("hello");
            composer.update(cx, |input, cx| input.set_text("hello, edited", cx));
            let generation = this.selection_generation;
            this.finish_new_session(summary_at("created", "New Task", &root), generation, cx);
            assert_eq!(this.selected_session.as_deref(), Some("created"));
            assert!(this.awaiting_first_token, "the send was dispatched");
            assert_eq!(
                this.prompt_history.last().map(String::as_str),
                Some("hello, edited")
            );
            assert_eq!(this.composer_text(cx).as_deref(), Some(""), "sent");
        });

        // A create that lands after another task was opened: nothing is
        // sent, the text goes back into the empty composer and into the
        // history, and the unused task's delete is requested.
        chat.update(cx, |this, cx| {
            this.set_active_session(
                summary_at("other", "Other", &root),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            this.awaiting_first_token = false;
            this.session_setup_pending = true;
            this.pending_first_send = pending("late");
            let stale = this.selection_generation - 1;
            this.finish_new_session(summary_at("late-task", "New Task", &root), stale, cx);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert!(!this.awaiting_first_token, "nothing was sent");
            assert_eq!(this.selected_session.as_deref(), Some("other"));
            assert_eq!(this.composer_text(cx).as_deref(), Some("late"));
            assert!(this.prompt_history.contains(&"late".to_string()));
            assert!(
                this.notice
                    .as_ref()
                    .is_some_and(|notice| notice.resolve().contains("back in the composer")),
                "{:?}",
                this.notice
            );

            // With text of its own in the composer, the message waits in
            // the history instead of replacing it.
            this.session_setup_pending = true;
            this.pending_first_send = pending("later");
            let stale = this.selection_generation - 1;
            this.finish_new_session(summary_at("later-task", "New Task", &root), stale, cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some("late"), "untouched");
            assert_eq!(
                this.prompt_history.last().map(String::as_str),
                Some("later")
            );
            assert!(
                this.notice
                    .as_ref()
                    .is_some_and(|notice| notice.resolve().contains("Press Up")),
                "{:?}",
                this.notice
            );
        });
    }

    /// The composer has one action button. It is Send, and it becomes Stop
    /// only while a run is active and nothing is waiting to go out. A draft
    /// turns it back into Send, including an image that is still encoding.
    /// The runtime's starting spinner stays Send too.
    #[gpui::test]
    fn test_the_composer_button_is_send_or_stop(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        let composer = chat.update(cx, |this, _| this.composer.clone().unwrap());

        fn shown(cx: &mut gpui::VisualTestContext) -> &'static str {
            // The second frame sees a composer observer that landed after
            // the text change.
            let mut send = false;
            let mut stop = false;
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                send = cx.debug_bounds("send-message").is_some();
                stop = cx.debug_bounds("stop-run").is_some();
            }
            match (send, stop) {
                (true, false) => "send",
                (false, true) => "stop",
                (true, true) => "both",
                (false, false) => "neither",
            }
        }

        assert_eq!(shown(cx), "send", "an idle empty composer offers Send");

        chat.update(cx, |this, cx| {
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            cx.notify();
        });
        assert_eq!(
            shown(cx),
            "stop",
            "a running composer with nothing queued offers Stop"
        );

        composer.update(cx, |input, cx| input.set_text("next turn", cx));
        assert_eq!(
            shown(cx),
            "send",
            "a draft during a run offers Send, which queues"
        );

        composer.update(cx, |input, cx| input.set_text("   ", cx));
        assert_eq!(shown(cx), "stop", "whitespace is not a draft");

        chat.update(cx, |this, cx| {
            this.draft_attachments = vec![DraftAttachment::for_test(1, "shot.png", false)];
            cx.notify();
        });
        assert_eq!(
            shown(cx),
            "send",
            "an image that is still encoding keeps Send instead of Stop"
        );

        chat.update(cx, |this, cx| {
            this.draft_attachments.clear();
            this.booting = true;
            cx.notify();
        });
        assert_eq!(
            shown(cx),
            "send",
            "starting the runtime keeps the Send spinner"
        );
    }

    /// A typed command that needs a task becomes the draft's first send
    /// and, like a message, stays in the composer until it runs; a create
    /// that is refused leaves it there too. A command that needs no task
    /// still clears. Before, the composer cleared once the create started,
    /// so text typed meanwhile went out in the command's place and the
    /// command never ran.
    #[gpui::test]
    fn test_a_typed_command_stays_on_show_until_it_runs(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            this.booting = false;
            this.slash_commands = vec![AgentSlashCommand {
                name: "deploy".to_string(),
                description: "Deploy the app".to_string(),
                input_hint: None,
            }];
            let composer = this.composer.clone().unwrap();

            composer.update(cx, |input, cx| input.set_text("/help", cx));
            this.send_text("/help".to_string(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some(""), "/help ran");

            // Refused while a project selection lands: the command stays.
            this.root_selecting = true;
            composer.update(cx, |input, cx| input.set_text("/deploy staging", cx));
            this.send_text("/deploy staging".to_string(), cx);
            assert!(!this.session_setup_pending);
            assert_eq!(this.composer_text(cx).as_deref(), Some("/deploy staging"));
            this.root_selecting = false;

            // The create starts, and the command stays on show meanwhile.
            this.send_text("/deploy staging".to_string(), cx);
            assert!(this.session_setup_pending);
            assert_eq!(
                this.pending_first_send,
                Some(FirstSend::Command("/deploy staging".to_string()))
            );
            assert_eq!(this.composer_text(cx).as_deref(), Some("/deploy staging"));

            // The task lands and the command runs, not a plain send.
            let generation = this.selection_generation;
            this.finish_new_session(summary_at("created", "New Task", &root), generation, cx);
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Loading skill…")
            );
            assert!(!this.awaiting_first_token, "no plain message went out");
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
        });
    }

    /// Opening another task while the first send is still creating its
    /// task takes the message out of the composer at once, into the
    /// history: the task opened never shows it, and the late create, whose
    /// task is deleted, puts nothing back. Before, the message stayed live
    /// in the other task's composer, and a late create put it back even
    /// after it had been sent there, inviting a duplicate.
    #[gpui::test]
    fn test_opening_another_task_takes_the_first_send_along(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            this.booting = false;
            let composer = this.composer.clone().unwrap();
            composer.update(cx, |input, cx| input.set_text("hello", cx));
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);
            let generation = this.selection_generation;

            // Task B is opened while the create is in flight.
            this.select_session("b", cx);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
            assert_eq!(
                this.prompt_history.last().map(String::as_str),
                Some("hello")
            );
            assert!(
                this.notice
                    .as_ref()
                    .is_some_and(|notice| notice.resolve().starts_with("Message not sent")),
                "{:?}",
                this.notice
            );

            // B lands, and what is sent there stays sent: the late create
            // puts nothing back.
            this.set_active_session(summary_at("b", "B", &root), Vec::new(), HashMap::new(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
            composer.update(cx, |input, cx| input.set_text("for b", cx));
            this.send_text("for b".to_string(), cx);
            assert_eq!(this.composer_text(cx).as_deref(), Some(""));
            this.finish_new_session(summary_at("late", "New Task", &root), generation, cx);
            assert!(!this.session_setup_pending);
            assert_eq!(this.selected_session.as_deref(), Some("b"));
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some(""),
                "nothing put back"
            );
        });
    }

    /// The project cannot be switched while the first send is creating its
    /// task in the visible one. Before, the draft moved away with the
    /// message still in it, waited for the old create to land, and was then
    /// told another task had been opened.
    #[gpui::test]
    fn test_project_switch_waits_for_the_first_send(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.selected_session = None;
            this.session_setup_pending = true;

            this.select_project_root(absolute_fixture_root("beta"), cx);
            assert!(!this.root_selecting, "the switch did not start");
            assert_eq!(this.project_root.as_deref(), Some("/work/alpha"));
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("Wait for the new task to be created, then switch projects")
            );

            // From a task on screen the switch goes ahead as before.
            this.selected_session = Some("s1".to_string());
            this.select_project_root(absolute_fixture_root("beta"), cx);
            assert!(this.root_selecting);
        });
    }

    /// A failed create leaves nothing behind and gives the message back.
    #[gpui::test]
    fn test_failed_create_keeps_the_draft(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());
            this.send_text("hello".to_string(), cx);
            assert!(this.session_setup_pending);

            this.fail_new_session("no runtime".into(), cx);

            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session, None);
            assert_eq!(
                this.notice.as_ref().map(UiText::resolve).as_deref(),
                Some("no runtime")
            );
        });
    }

    /// Screen readers hear the empty screen's title as its level 1 heading,
    /// named by the words on screen in the chosen language.
    #[test]
    fn test_the_empty_title_is_a_level_one_heading_named_by_its_text() {
        use crate::ui::i18n::{TestLocalizationGuard, apply_preference};
        use gpui::Element;
        let _locale = TestLocalizationGuard::enable();
        let mut names = Vec::new();
        for locale in ["en", "de"] {
            apply_preference(Some(locale));
            let text = tr("chat-empty-title");
            let title = empty_title(text.clone());
            // GPUI leaves an element without an id out of the tree.
            assert_eq!(
                Element::id(&title),
                Some(gpui::ElementId::from("empty-title"))
            );
            assert_eq!(title.a11y_role(), Some(gpui::Role::Heading), "{locale}");
            let mut node = gpui::accesskit::Node::new(gpui::Role::Heading);
            title.write_a11y_info(&mut node);
            assert_eq!(node.level(), Some(1), "{locale}");
            assert_eq!(node.label(), Some(text.as_ref()), "{locale}");
            names.push(text);
        }
        assert_ne!(names[0], names[1], "the heading's name follows the locale");
    }

    /// Commands that act on a task, and `/btw`, create the task first on
    /// the empty screen; commands that do not need one run at once.
    #[gpui::test]
    fn test_commands_on_the_empty_screen_create_the_task_first(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.selected_session = None;
            this.project_root = Some("/work/alpha".to_string());

            // No task needed: `/help` answers on the empty screen.
            assert!(this.try_command(None, "/help", cx));
            assert!(!this.session_setup_pending);

            this.send_text("/btw what is this".to_string(), cx);
            assert!(this.session_setup_pending);
            assert_eq!(
                this.pending_first_send,
                Some(FirstSend::SideQuestion("what is this".to_string()))
            );
            this.fail_new_session("no runtime".into(), cx);

            this.slash_commands = vec![AgentSlashCommand {
                name: "deploy".to_string(),
                description: "Deploy the app".to_string(),
                input_hint: None,
            }];
            assert!(this.try_command(None, "/deploy staging", cx));
            assert_eq!(
                this.pending_first_send,
                Some(FirstSend::Command("/deploy staging".to_string()))
            );
            // Unknown commands still fall through to a normal send.
            this.fail_new_session("no runtime".into(), cx);
            assert!(!this.try_command(None, "/definitely-not-a-command", cx));
        });
    }

    /// An external-agent row, as the draft defaults or created task reports it.
    fn external_agent_row(name: &str, enabled: bool, available: bool) -> AgentSessionMcpServer {
        AgentSessionMcpServer {
            name: name.to_string(),
            kind: AgentSessionIntegrationKind::ExternalAgent,
            display_name: name.to_uppercase(),
            description: String::new(),
            transport: "external_agent".to_string(),
            enabled,
            available,
        }
    }

    /// A configured MCP server, as the settings page saves it.
    fn mcp_server(name: &str, enabled: bool) -> AgentMcpServer {
        AgentMcpServer {
            name: name.to_string(),
            description: String::new(),
            enabled,
            timeout_seconds: 30,
            transport: AgentMcpTransport::Stdio {
                command: format!("{name}-mcp"),
                argv: Vec::new(),
                environment: Vec::new(),
            },
        }
    }

    /// The first task uses the displayed switches even before project saves
    /// complete, and refreshing the catalog preserves draft edits.
    #[gpui::test]
    fn test_draft_chips_preserve_the_first_tasks_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.selected_session = None;
            this.draft = true;
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                None,
                "before the rows load the task takes the defaults"
            );

            this.set_draft_mcp_defaults(vec![
                draft_mcp_row(mcp_server("docs", true)),
                draft_mcp_row(mcp_server("wiki", false)),
            ]);
            assert_eq!(this.mcp_enabled_count, 1);
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(vec!["docs".to_string()])
            );
            this.toggle_session_mcp(
                "docs".to_string(),
                AgentSessionIntegrationKind::Mcp,
                false,
                cx,
            );
            assert_eq!(this.mcp_enabled_count, 0);
            assert!(!this.session_mcp[0].enabled);
            assert_eq!(
                this.draft_mcp_changes,
                vec![DraftMcpChange {
                    name: "docs".to_string(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    enabled: false,
                }]
            );
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(Vec::new()),
                "a server switched off is left out, not defaulted back in"
            );
            // The rows reload (the chip opened again, settings returned):
            // the switch survives, and a row that went away drops its toggle.
            this.set_draft_mcp_defaults(vec![
                draft_mcp_row(mcp_server("docs", true)),
                draft_mcp_row(mcp_server("wiki", false)),
            ]);
            assert!(!this.session_mcp[0].enabled, "the toggle carries over");
            assert_eq!(this.mcp_enabled_count, 0);
            this.set_draft_mcp_defaults(vec![draft_mcp_row(mcp_server("wiki", false))]);
            assert!(this.draft_mcp_changes.is_empty());
            // Toggling back replaces the entry instead of stacking.
            this.toggle_session_mcp(
                "wiki".to_string(),
                AgentSessionIntegrationKind::Mcp,
                true,
                cx,
            );
            this.toggle_session_mcp(
                "wiki".to_string(),
                AgentSessionIntegrationKind::Mcp,
                false,
                cx,
            );
            assert_eq!(this.draft_mcp_changes.len(), 1);
            assert!(!this.draft_mcp_changes[0].enabled);
            // A task selection ends the draft.
            this.clear_selected_session_presentation(cx);
            assert!(this.draft_mcp_changes.is_empty());
            assert!(this.draft_mcp_defaults.is_none());
        });
    }

    #[gpui::test]
    fn test_draft_mcp_spelling_changes_preserve_pending_choices(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            let root = absolute_fixture_root("work");
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.draft = true;
            this.project_mcp_save_pending = true;
            for enabled in [true, false] {
                this.project_mcp_saves.push_back(ProjectMcpSave {
                    root: root.clone(),
                    name: "Docs".into(),
                    enabled,
                });
            }
            this.draft_mcp_changes = ["Docs", "docs-extra"]
                .into_iter()
                .map(|name| DraftMcpChange {
                    name: name.into(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    enabled: false,
                })
                .collect();
            this.set_draft_mcp_defaults(vec![
                draft_mcp_row(mcp_server("D o c s", true)),
                draft_mcp_row(mcp_server("docs-extra", true)),
                draft_mcp_row(mcp_server("docsextra", true)),
            ]);
            assert_eq!(this.draft_mcp_changes.len(), 2);
            assert!(!this.session_mcp[0].enabled, "the renamed server keeps OFF");
            assert!(!this.session_mcp[1].enabled);
            assert!(
                this.session_mcp[2].enabled,
                "distinct server keys remain separate"
            );
            assert_eq!(this.draft_mcp_names(), Some(vec!["docsextra".into()]));
            let task_mcp = vec![
                draft_mcp_row(mcp_server("D o c s", true)),
                draft_mcp_row(mcp_server("docs-extra", false)),
                draft_mcp_row(mcp_server("docsextra", true)),
            ];
            assert_eq!(
                this.new_session_changes(&summary_at("created", "New Task", &root), &task_mcp)
                    .mcp,
                vec![DraftMcpChange {
                    name: "D o c s".into(),
                    kind: AgentSessionIntegrationKind::Mcp,
                    enabled: false,
                }],
                "an ON selection under the old spelling still needs its OFF restriction"
            );
        });
        screen.update(cx, |this, cx| {
            for enabled in [true, false] {
                this.toggle_session_mcp(
                    "D o c s".into(),
                    AgentSessionIntegrationKind::Mcp,
                    enabled,
                    cx,
                );
            }
            assert_eq!(
                this.project_mcp_saves.len(),
                2,
                "the same queued identity coalesces"
            );
            assert!(!this.project_mcp_saves.back().unwrap().enabled);
            assert_eq!(this.draft_mcp_changes.len(), 2);
        });
    }

    /// Run the executor until `done` holds. Backend calls answer from the
    /// tokio runtime, which the test executor does not drive, so the wait
    /// polls with a bound instead of parking once.
    fn wait_until(
        chat: &Entity<ChatScreen>,
        cx: &mut gpui::VisualTestContext,
        what: &str,
        done: impl Fn(&ChatScreen) -> bool,
    ) {
        for _ in 0..500 {
            cx.run_until_parked();
            if chat.update(cx, |this, _| done(this)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let state = chat.update(cx, |this, _| {
            format!(
                "draft={}, project={:?}, defaults_loaded={}, queued_saves={}, save_pending={}, \
                 defaults_generation={}, selection_generation={}, notice={:?}",
                this.draft,
                this.project_root,
                this.draft_mcp_defaults.is_some(),
                this.project_mcp_saves.len(),
                this.project_mcp_save_pending,
                this.draft_mcp_generation,
                this.selection_generation,
                this.notice,
            )
        });
        panic!("{what} did not happen: {state}");
    }

    /// A backend whose configuration and data live under a temporary XDG
    /// root, with `servers` saved through its own API, so a test can read
    /// them back without touching the real configuration.
    fn backend_with_mcp_servers(
        cx: &mut TestAppContext,
        tag: &str,
        servers: Vec<AgentMcpServer>,
    ) -> Arc<crate::backend::AgentBackend> {
        let dir =
            std::env::temp_dir().join(format!("maple-agent-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let backend = {
            // The roots are read at construction; no other test may build
            // a backend or read settings while the swap is live.
            let _guard = SETTINGS_LOCK.lock();
            let previous_config = std::env::var_os("XDG_CONFIG_HOME");
            let previous_data = std::env::var_os("XDG_DATA_HOME");
            unsafe {
                std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
                std::env::set_var("XDG_DATA_HOME", dir.join("data"));
            }
            let backend = crate::backend::AgentBackend::for_test(
                "http://127.0.0.1:9".to_string(),
                String::new(),
            );
            unsafe {
                match previous_config {
                    Some(value) => std::env::set_var("XDG_CONFIG_HOME", value),
                    None => std::env::remove_var("XDG_CONFIG_HOME"),
                }
                match previous_data {
                    Some(value) => std::env::set_var("XDG_DATA_HOME", value),
                    None => std::env::remove_var("XDG_DATA_HOME"),
                }
            }
            Arc::new(backend.expect("backend"))
        };
        // The save runs on the backend's own runtime; wait for it here.
        let (sender, receiver) = std::sync::mpsc::channel();
        {
            let backend = backend.clone();
            backend.clone().spawn(async move {
                let _ = sender.send(backend.save_mcp_servers("user", servers).await);
            });
        }
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("save task")
            .expect("servers saved");
        cx.executor().allow_parking();
        backend
    }

    fn await_backend_result<T: Send + 'static>(
        backend: &Arc<crate::backend::AgentBackend>,
        request: impl std::future::Future<Output = Result<T, String>> + Send + 'static,
    ) -> T {
        let (sender, receiver) = std::sync::mpsc::channel();
        backend.spawn(async move {
            let _ = sender.send(request.await);
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("backend task finished")
            .expect("backend operation succeeded")
    }

    fn register_test_project(
        backend: &Arc<crate::backend::AgentBackend>,
        root: &str,
    ) -> Vec<RecentProjectRoot> {
        let owner = backend.clone();
        let root = root.to_string();
        vec![
            await_backend_result(backend, async move {
                owner.select_project_root("user", root).await
            })
            .project,
        ]
    }

    fn mcp_project(tag: &str) -> String {
        let root = std::env::temp_dir().join(format!(
            "maple-agent-test-mcp-project-{tag}-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap().to_string_lossy().to_string()
    }

    /// Choosing another folder keeps the Maple workspace in the roots the
    /// screen applies: the selection answer offers it like the list does.
    /// Before, the workspace left both project menus until the next start.
    #[gpui::test]
    fn test_project_selection_keeps_offering_the_maple_workspace(cx: &mut TestAppContext) {
        let Some(workspace) = maple_agent::agent::default_maple_workspace_path() else {
            return;
        };
        let backend = backend_with_mcp_servers(cx, "maple-workspace-offer", Vec::new());
        let other = std::env::temp_dir().join(format!(
            "maple-agent-test-other-root-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&other).unwrap();
        let other = other.canonicalize().unwrap().to_string_lossy().to_string();
        let (sender, receiver) = std::sync::mpsc::channel();
        {
            let backend = backend.clone();
            let other = other.clone();
            backend.clone().spawn(async move {
                let result = async {
                    let selected = backend.select_project_root("user", other).await?;
                    let page = backend
                        .list_projects(
                            "user",
                            crate::backend::ProjectPageRequest {
                                cursor: None,
                                limit: 50,
                            },
                        )
                        .await?;
                    Ok::<_, String>((selected, page))
                }
                .await;
                let _ = sender.send(result);
            });
        }
        let (registration, page) = receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .expect("select task")
            .expect("project selected");
        assert_eq!(registration.project_root, other);
        let roots: Vec<String> = page.projects.into_iter().map(|root| root.root).collect();
        assert_eq!(
            roots,
            vec![other.clone(), workspace.to_string_lossy().to_string()]
        );
        let _ = std::fs::remove_dir_all(&other);
    }

    /// A curated integration card as the runtime catalog projects it.
    fn integration_card(
        id: &str,
        availability: maple_agent::agent::AgentIntegrationAvailability,
        backend: Option<maple_agent::agent::AgentIntegrationBackend>,
        enabled_for_new_tasks: bool,
    ) -> maple_agent::agent::AgentIntegration {
        maple_agent::agent::AgentIntegration {
            id: id.to_string(),
            name: id.to_uppercase(),
            description: format!("{id} card"),
            availability,
            backend,
            version: None,
            permissions: None,
            setup_available: false,
            enabled_for_new_tasks,
            detail: None,
        }
    }

    /// The draft's rows are the rows a new task would get: the configured
    /// servers, the external agents enabled in Settings (on by default,
    /// available when installed), and the CUA integration under its own id,
    /// on when it is the default. Before, only custom servers were listed,
    /// so Codex, Claude Code and CUA could not be enabled for the first turn.
    #[test]
    fn test_draft_rows_include_the_curated_integrations() {
        use maple_agent::agent::{AgentIntegrationAvailability, AgentIntegrationBackend};
        let rows = draft_mcp_rows(
            vec![mcp_server("docs", true), mcp_server("Cua Driver", true)],
            &[
                integration_card(
                    "cua-driver",
                    AgentIntegrationAvailability::Available,
                    Some(AgentIntegrationBackend::Embedded),
                    true,
                ),
                integration_card("codex", AgentIntegrationAvailability::Available, None, true),
                integration_card(
                    "claude",
                    AgentIntegrationAvailability::SetupRequired,
                    None,
                    true,
                ),
                integration_card("other", AgentIntegrationAvailability::Available, None, true),
            ],
        );
        let summary: Vec<(&str, AgentSessionIntegrationKind, bool, bool, &str)> = rows
            .iter()
            .map(|row| {
                (
                    row.name.as_str(),
                    row.kind,
                    row.enabled,
                    row.available,
                    row.transport.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "docs",
                    AgentSessionIntegrationKind::Mcp,
                    true,
                    true,
                    "stdio"
                ),
                (
                    "codex",
                    AgentSessionIntegrationKind::ExternalAgent,
                    true,
                    true,
                    "external_agent"
                ),
                (
                    "claude",
                    AgentSessionIntegrationKind::ExternalAgent,
                    true,
                    false,
                    "external_agent"
                ),
                (
                    "cua-driver",
                    AgentSessionIntegrationKind::Mcp,
                    true,
                    true,
                    "embedded"
                ),
            ],
            "the CUA-named custom server is shadowed; Claude Code is listed but not installed; an unknown card is not an external agent"
        );
        assert_eq!(rows[1].display_name, "CODEX");

        // Without a stored CUA choice the row is unconfigured and off; an
        // embedded choice whose grants are missing is on but unavailable.
        let rows = draft_mcp_rows(
            Vec::new(),
            &[integration_card(
                "cua-driver",
                AgentIntegrationAvailability::NotDetected,
                None,
                false,
            )],
        );
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].enabled && !rows[0].available);
        assert_eq!(rows[0].transport, "unconfigured");
        let rows = draft_mcp_rows(
            Vec::new(),
            &[integration_card(
                "cua-driver",
                AgentIntegrationAvailability::SetupRequired,
                Some(AgentIntegrationBackend::Embedded),
                true,
            )],
        );
        assert!(rows[0].enabled && !rows[0].available);
        assert_eq!(rows[0].transport, "embedded");
        // No catalog at all: the servers alone, as before.
        let rows = draft_mcp_rows(vec![mcp_server("docs", false)], &[]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "docs");
    }

    /// Maple switched on in Settings is on for a new task's draft, with
    /// nothing to set up, and its row reads in the person's language; off
    /// in Settings, the draft has no Maple row.
    #[test]
    fn test_draft_rows_offer_maple_only_while_settings_enable_it() {
        use maple_agent::agent::AgentIntegrationAvailability;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let mut maple =
            integration_card("maple", AgentIntegrationAvailability::Available, None, true);
        maple.name = "Maple".to_string();
        let rows = draft_mcp_rows(Vec::new(), std::slice::from_ref(&maple));
        let [row] = &rows[..] else {
            panic!("one Maple row: {rows:?}");
        };
        assert_eq!(row.name, "maple");
        assert_eq!(row.display_name, "Maple");
        assert_eq!(row.kind, AgentSessionIntegrationKind::ExternalAgent);
        assert!(row.enabled && row.available);
        crate::ui::i18n::apply_preference(Some("de"));
        assert!(
            crate::ui::chat::composer::composer_integration_description(row)
                .starts_with("Erlaube einer Aufgabe, Arbeit an ein anderes Maple-Modell")
        );

        maple.enabled_for_new_tasks = false;
        assert!(draft_mcp_rows(Vec::new(), &[maple]).is_empty());
    }

    /// The strip's integrations on the draft go through the same handler
    /// as on a task. It shows the rows a new task would get, read from the
    /// configuration; a switch flipped there survives the menu being
    /// opened again and decides the create request; and the Send button
    /// starts the create with that request. Before, opening the menu
    /// emptied the rows ("No integrations available for this task").
    #[gpui::test]
    fn test_integrations_chip_lists_and_toggles_the_drafts_rows(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(
            cx,
            "draft-chip",
            vec![mcp_server("docs", true), mcp_server("wiki", false)],
        );
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("draft-chip"));
            this.selected_session = None;
            this.new_session(cx);
        });
        wait_until(&chat, cx, "the draft's rows loading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, _| {
            let rows: Vec<(&str, bool)> = this
                .session_mcp
                .iter()
                .map(|row| (row.name.as_str(), row.enabled))
                .collect();
            // The curated CUA row follows the servers, unconfigured here;
            // no external agent is enabled in this fresh configuration.
            assert_eq!(
                rows,
                vec![("docs", true), ("wiki", false), ("cua-driver", false)]
            );
            assert!(!this.session_mcp[2].available);
            assert_eq!(this.mcp_enabled_count, 1);
        });

        press(cx, "mcp-menu");
        assert_eq!(open_menu(&chat, cx), "Integrations");
        chat.update(cx, |this, _| {
            assert_eq!(this.session_mcp.len(), 3, "opening the chip keeps the rows");
        });
        assert!(
            cx.debug_bounds("mcp-Mcp-docs").is_some(),
            "the docs row is in the menu"
        );

        press(cx, "mcp-Mcp-docs");
        chat.update(cx, |this, _| {
            assert!(!this.session_mcp[0].enabled);
            assert_eq!(this.mcp_enabled_count, 0);
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(Vec::new())
            );
        });

        // With none on, the strip keeps the integrations. Opening them again
        // reloads the rows; the switch stays off.
        chat.update(cx, |this, cx| {
            this.popup.close(cx);
            this.draft_mcp_defaults = None;
        });
        cx.run_until_parked();
        press(cx, "mcp-menu");
        assert_eq!(open_menu(&chat, cx), "Integrations");
        wait_until(&chat, cx, "the rows reloading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, _| {
            assert!(
                !this.session_mcp[0].enabled,
                "the toggle survived the reload"
            );
        });
        press(cx, "mcp-Mcp-wiki");
        chat.update(cx, |this, _| {
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(vec!["wiki".to_string()])
            );
        });

        // The Send button starts the create with the draft's request.
        chat.update(cx, |this, cx| {
            this.popup.close(cx);
            this.composer
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("hello", cx));
        });
        press(cx, "send-message");
        // The create runs against a backend without a runtime and fails
        // at once; that failure is the proof the button reached it.
        wait_until(&chat, cx, "the create settling", |this| {
            !this.session_setup_pending
        });
        chat.update(cx, |this, cx| {
            assert!(this.notice.is_some(), "the create's failure is reported");
            assert_eq!(
                this.composer.clone().unwrap().read(cx).text(),
                "hello",
                "the text is back in the composer"
            );
            assert!(this.draft, "the draft is still on screen");
        });
    }

    #[gpui::test]
    fn test_draft_mcp_defaults_follow_the_project_and_save_the_last_click(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(
            cx,
            "project-mcp-drafts",
            vec![mcp_server("docs", true), mcp_server("wiki", false)],
        );
        let alpha = mcp_project("draft-alpha");
        let beta = mcp_project("draft-beta");
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(alpha.clone());
            this.new_session(cx);
        });
        wait_until(&chat, cx, "alpha's integration defaults", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            this.selected_model = Some("chosen-model".to_string());
            this.composer
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("keep this draft", cx));
            for enabled in [false, true, false] {
                this.toggle_session_mcp(
                    "docs".to_string(),
                    AgentSessionIntegrationKind::Mcp,
                    enabled,
                    cx,
                );
            }
            assert_eq!(this.project_mcp_saves.len(), 2, "waiting clicks coalesce");
            assert!(!this.project_mcp_saves.back().unwrap().enabled);
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(Vec::new()),
                "pending project writes do not change the first task's selection"
            );
            this.toggle_session_mcp(
                CUA_DRIVER_ID.to_string(),
                AgentSessionIntegrationKind::Mcp,
                true,
                cx,
            );
            assert_eq!(this.project_mcp_saves.len(), 2, "CUA is task state");
            this.land_project_selection(beta.clone(), this.selection_generation, cx);
            assert!(this.draft_mcp_defaults.is_none());
            assert!(
                this.session_mcp
                    .iter()
                    .all(|row| !is_custom_mcp(&row.name, row.kind))
            );
        });
        wait_until(&chat, cx, "beta's defaults and alpha's saves", |this| {
            this.draft_mcp_defaults.is_some() && this.project_mcp_saves.is_empty()
        });
        chat.update(cx, |this, cx| {
            assert!(
                this.session_mcp
                    .iter()
                    .find(|row| row.name == "docs")
                    .unwrap()
                    .enabled
            );
            assert!(
                !this
                    .session_mcp
                    .iter()
                    .find(|row| row.name == "wiki")
                    .unwrap()
                    .enabled
            );
            assert!(
                this.session_mcp
                    .iter()
                    .find(|row| row.name == CUA_DRIVER_ID)
                    .unwrap()
                    .enabled
            );
            assert_eq!(
                this.composer.clone().unwrap().read(cx).text(),
                "keep this draft"
            );
            assert_eq!(this.selected_model.as_deref(), Some("chosen-model"));
            this.land_project_selection(alpha.clone(), this.selection_generation, cx);
        });
        wait_until(&chat, cx, "alpha's saved default", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            assert!(
                !this
                    .session_mcp
                    .iter()
                    .find(|row| row.name == "docs")
                    .unwrap()
                    .enabled
            );
            this.new_session(cx);
        });
        wait_until(&chat, cx, "another draft in alpha", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, _| {
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(Vec::new())
            );
            assert!(this.notice.is_none(), "project saves succeeded");
        });
    }

    #[gpui::test]
    fn test_fresh_draft_send_waits_for_pending_project_mcp_choices(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(
            cx,
            "pending-project-mcp-send",
            vec![mcp_server("docs", false)],
        );
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("pending-send"));
            this.new_session(cx);
        });
        wait_until(&chat, cx, "initial draft defaults", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            for enabled in [true, false] {
                this.toggle_session_mcp(
                    "docs".into(),
                    AgentSessionIntegrationKind::Mcp,
                    enabled,
                    cx,
                );
            }
            this.new_session(cx);
            this.send_text("hello".into(), cx);
            assert!(this.first_send_waiting_for_mcp);
            assert!(this.session_setup_pending);
            assert!(this.pending_first_send.is_some());
        });
        // No runtime is started: the resumed create fails, returning the text.
        wait_until(&chat, cx, "resumed first send", |this| {
            !this.session_setup_pending && this.project_mcp_saves.is_empty()
        });
        chat.update(cx, |this, cx| {
            assert!(!this.first_send_waiting_for_mcp);
            assert!(this.draft_mcp_defaults.is_some());
            assert_eq!(
                this.new_session_request().unwrap().mcp_server_names,
                Some(Vec::new())
            );
            assert_eq!(this.composer.clone().unwrap().read(cx).text(), "hello");
            assert!(
                this.notice.is_some(),
                "the create resumed and reported its failure"
            );

            for enabled in [true, false] {
                this.toggle_session_mcp(
                    "docs".into(),
                    AgentSessionIntegrationKind::Mcp,
                    enabled,
                    cx,
                );
            }
            this.new_session(cx);
            this.send_text("another message".into(), cx);
            assert!(this.first_send_waiting_for_mcp);
            this.select_session("another-task", cx);
            assert!(!this.first_send_waiting_for_mcp);
            assert!(
                !this.session_setup_pending,
                "navigation releases the catalog wait"
            );
            assert!(this.pending_first_send.is_none());
        });
    }

    #[gpui::test]
    fn reconnect_cancels_a_draft_catalog_wait_and_reloads_project_defaults(
        cx: &mut TestAppContext,
    ) {
        let backend =
            backend_with_mcp_servers(cx, "project-mcp-reconnect", vec![mcp_server("docs", true)]);
        let root = mcp_project("project-mcp-reconnect");
        let (chat, cx) = chat_window_in(cx, backend.clone(), |this, cx| {
            this.project_root = Some(root.clone());
            this.new_session(cx);
        });
        wait_until(&chat, cx, "initial project defaults", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            // A first send is waiting for its draft's catalog, before any task
            // or prompt has reached the host.
            this.draft_mcp_defaults = None;
            this.session_setup_pending = true;
            this.first_send_waiting_for_mcp = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "keep this unsent message".into(),
                steer: false,
            });
            this.fill_empty_composer("keep this unsent message", cx);
            this.handle_service_event(AgentServiceEvent::HostReconnecting, cx);
            assert!(
                !this.session_setup_pending,
                "a disconnected catalog wait must end"
            );
            assert!(!this.first_send_waiting_for_mcp);
            assert!(
                this.pending_first_send.is_none(),
                "recovery must not send later"
            );
        });

        // Another client changes the host-owned default while desktop is away.
        let (sender, receiver) = std::sync::mpsc::channel();
        let target = root.clone();
        backend.clone().spawn(async move {
            let _ = sender.send(
                backend
                    .set_project_mcp_server_enabled("user", &target, "docs", false)
                    .await,
            );
        });
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .unwrap()
            .unwrap();
        chat.update(cx, |this, cx| {
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: Some(root.clone()),
                        recent_roots: Vec::new(),
                        latest: None,
                        sessions: Vec::new(),
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: true,
                        project_root: Some(root),
                        model: None,
                        active_runs: HashMap::new(),
                    },
                    selected: None,
                },
                this.selection_generation,
                cx,
            );
        });
        wait_until(&chat, cx, "project defaults after reconnect", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            assert_eq!(this.draft_mcp_names(), Some(Vec::new()));
            assert_eq!(
                this.composer_text(cx).as_deref(),
                Some("keep this unsent message")
            );
            assert!(this.selected_session.is_none());
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
        });
    }

    #[gpui::test]
    fn test_removing_project_cancels_catalog_wait_and_opens_empty_fallback(
        cx: &mut TestAppContext,
    ) {
        let backend = backend_with_mcp_servers(cx, "remove-waiting-project", Vec::new());
        let alpha = mcp_project("remove-waiting-alpha");
        let beta = mcp_project("remove-waiting-beta");
        // A task in each project, both carrying unseen markers. The test
        // runtime is not running, so the archived project's task is
        // already archived and the archive asks the backend for nothing.
        let mut alpha_task = summary_at("alpha-task", "Alpha", &alpha);
        alpha_task.state = AgentTaskState::Archived;
        let beta_task = summary_at("beta-task", "Beta", &beta);
        let (alpha_id, beta_id) = (alpha_task.id.clone(), beta_task.id.clone());
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.selected_session = None;
            this.sessions = vec![alpha_task, beta_task];
            for id in [&alpha_id, &beta_id] {
                this.completed_unread_sessions.insert(id.clone());
                this.failed_unread_sessions.insert(id.clone());
            }
            this.project_root = Some(alpha.clone());
            this.recent_roots = vec![recent_root(&alpha), recent_root(&beta)];
            this.draft = true;
            this.session_setup_pending = true;
            this.first_send_waiting_for_mcp = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "keep the unsent prompt".into(),
                steer: false,
            });
            this.composer.clone().unwrap().update(cx, |input, cx| {
                input.set_text("keep the unsent prompt", cx);
            });
            this.archive_root(&alpha, cx);
        });
        wait_until(&chat, cx, "empty fallback after project removal", |this| {
            this.project_root.as_deref() == Some(beta.as_str())
                && this.draft
                && this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, _| {
            assert!(!this.first_send_waiting_for_mcp);
            assert!(!this.session_setup_pending);
            assert!(this.pending_first_send.is_none());
            assert_eq!(this.selected_session, None);
            assert!(
                this.sessions
                    .iter()
                    .all(|session| session.id == alpha_id || session.id == beta_id),
                "no task was created for the withdrawn send"
            );
            // The archived project's markers go with it; the other's stay.
            assert!(!this.completed_unread_sessions.contains(&alpha_id));
            assert!(!this.failed_unread_sessions.contains(&alpha_id));
            assert!(this.completed_unread_sessions.contains(&beta_id));
            assert!(this.failed_unread_sessions.contains(&beta_id));
            assert!(
                this.prompt_history
                    .iter()
                    .any(|text| text == "keep the unsent prompt")
            );
        });
    }

    /// An empty task persisted by an older build is not opened by the
    /// boot auto-select: the new-task screen stands in for it.
    #[gpui::test]
    fn test_auto_select_skips_an_empty_task(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.selected_session = None;
            let mut empty = summary_at("blank", "New Task", "/work/alpha");
            empty.message_count = 0;
            let requested = this.selection_generation;

            this.apply_session_list(vec![empty], requested, cx);

            assert_eq!(this.selected_session, None);
            assert!(!this.session_setup_pending);
            assert!(this.draft, "the fallback is a draft like any other");

            // On a fresh screen (the draft left), a task with a message
            // under the same root still opens.
            this.clear_selected_session_presentation(cx);
            this.selection_generation = requested;
            this.apply_session_list(
                vec![
                    summary_at("blank", "New Task", "/work/alpha"),
                    summary_at("real", "Real", "/work/alpha"),
                ]
                .into_iter()
                .map(|mut summary| {
                    if summary.id == "blank" {
                        summary.message_count = 0;
                    }
                    summary
                })
                .collect(),
                requested,
                cx,
            );
            assert_eq!(this.loading_session.as_deref(), Some("real"));
        });
    }

    /// "New Task" during boot is a draft: the boot's list refresh, which
    /// captures the generation after the click, and the local bootstrap's
    /// newest transcript both leave it alone. Before, the old task opened
    /// under the text being typed, and Enter sent it there.
    #[gpui::test]
    fn test_boot_auto_select_does_not_replace_a_draft(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.selected_session = None;
            this.booting = true;

            this.new_session(cx);
            assert!(this.draft, "New Task works while the runtime boots");
            assert_eq!(this.selected_session, None);

            let generation = this.selection_generation;
            let old = summary_at("old", "Old", "/work/alpha");
            this.apply_session_list(vec![old.clone()], generation, cx);
            assert!(this.draft);
            assert_eq!(this.selected_session, None);
            assert_eq!(this.loading_session, None, "no task load started");
            assert_eq!(this.sessions.len(), 1, "the list still updates");

            this.apply_bootstrap(
                crate::backend::LocalBootstrap {
                    questions: Vec::new(),
                    project_root: Some("/work/alpha".to_string()),
                    sessions: vec![old.clone()],
                    recent_roots: Vec::new(),
                    latest: Some(maple_agent::agent::AgentSessionDetail {
                        timeline_revision: 0,
                        session: old.clone(),
                        timeline: vec![user_item("u1", "earlier")],
                        mcp_errors: Vec::new(),
                        queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                            revision: 0,
                            items: Vec::new(),
                        },
                    }),
                },
                HashMap::new(),
                0,
                cx,
            );
            assert!(this.draft);
            assert_eq!(this.selected_session, None);
            assert!(this.timeline.is_empty());

            // Opening a task ends the draft; the next list may auto-select.
            this.set_active_session(old, Vec::new(), HashMap::new(), cx);
            assert!(!this.draft);
            this.clear_selected_session_presentation(cx);
            assert!(!this.draft);
            let generation = this.selection_generation;
            this.apply_session_list(
                vec![summary_at("old", "Old", "/work/alpha")],
                generation,
                cx,
            );
            assert_eq!(this.loading_session.as_deref(), Some("old"));
        });
    }

    /// A project switched while a draft shows moves the draft: its chips
    /// stay, and the new project's latest task is not opened over it.
    /// Without a draft the switch clears the screen and the list refresh
    /// auto-selects as before.
    #[gpui::test]
    fn test_project_switch_keeps_the_draft(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use maple_agent::agent::AgentPermissionMode;
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.new_session(cx);
            this.set_permission_mode(AgentPermissionMode::ReadOnly, cx);
            let generation = this.selection_generation;

            this.land_project_selection("/work/beta".to_string(), generation, cx);

            assert!(this.draft);
            assert_eq!(this.selected_session, None);
            assert_eq!(this.project_root.as_deref(), Some("/work/beta"));
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "the draft's chips stay"
            );
            let generation = this.selection_generation;
            this.apply_session_list(vec![summary_at("b1", "Beta", "/work/beta")], generation, cx);
            assert_eq!(this.selected_session, None);
            assert_eq!(this.loading_session, None);

            // A stale landing (a task clicked meanwhile) changes nothing.
            this.land_project_selection("/work/stale".to_string(), generation - 1, cx);
            assert_eq!(this.project_root.as_deref(), Some("/work/beta"));

            this.set_active_session(
                summary_at("b1", "Beta", "/work/beta"),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            let generation = this.selection_generation;
            this.land_project_selection("/work/gamma".to_string(), generation, cx);
            assert!(!this.draft);
            assert_eq!(this.selected_session, None);
            let generation = this.selection_generation;
            this.apply_session_list(
                vec![summary_at("g1", "Gamma", "/work/gamma")],
                generation,
                cx,
            );
            assert_eq!(this.loading_session.as_deref(), Some("g1"));
        });
    }

    #[gpui::test]
    fn test_history_reload_keeps_a_task_switch_alive(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.select_session("s2", cx);
            let switching = this.selection_generation;
            // Compaction on the task still on screen must not cancel the
            // load of the task the user just clicked.
            this.reload_timeline("s1", cx);
            assert_eq!(this.selection_generation, switching);
            let reload = this.reload_generation;
            this.select_session("s3", cx);
            assert_ne!(this.selection_generation, switching);
            assert_ne!(this.reload_generation, reload, "a select drops reloads");
        });
    }

    fn remote_folder_screen(cx: &mut TestAppContext) -> Entity<ChatScreen> {
        let _guard = SETTINGS_LOCK.lock();
        cx.executor().allow_parking();
        let backend = Arc::new(AgentBackend::for_remote_test("peer").unwrap());
        cx.new(|cx| {
            let mut screen = ChatScreen::new_inner_for_test(backend, "user".into(), cx);
            screen.selected_session = Some("s1".into());
            screen
        })
    }

    fn remote_folder_window(
        cx: &mut TestAppContext,
        setup: impl FnOnce(&mut ChatScreen, &mut Context<ChatScreen>),
    ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
        let backend = {
            let _guard = SETTINGS_LOCK.lock();
            Arc::new(AgentBackend::for_remote_test("peer").unwrap())
        };
        chat_window_in(cx, backend, setup)
    }

    #[gpui::test]
    fn local_folder_picker_uses_native_dialog_and_cancel_preserves_context(
        cx: &mut TestAppContext,
    ) {
        let (screen, cx) = chat_window(cx, |_, _| {});
        let generation = screen.update(cx, |this, cx| {
            assert!(this.fill_empty_composer("Keep this draft", cx));
            this.choose_root_dialog_with_intent(true, cx);
            this.choose_root_dialog(cx);
            assert!(this.root_picker_open);
            assert!(this.project_folder_dialog.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            this.selection_generation
        });
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories);
            assert!(!options.files && !options.multiple);
            None
        });
        cx.run_until_parked();
        assert!(
            !cx.did_prompt_for_paths(),
            "duplicate clicks must not queue another picker"
        );
        screen.update(cx, |this, cx| {
            assert!(!this.root_picker_open);
            assert!(this.project_folder_dialog.is_none());
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert_eq!(this.selection_generation, generation);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep this draft"));
        });
    }

    #[gpui::test]
    fn native_folder_picker_ignores_selection_after_navigation(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.choose_root_dialog(cx);
            this.begin_navigation();
            this.selected_session = Some("newer".into());
        });
        cx.simulate_path_prompt_response(|_| Some(vec![absolute_fixture_root("stale").into()]));
        cx.run_until_parked();
        screen.update(cx, |this, _| {
            assert!(!this.root_picker_open && !this.root_selecting);
            assert_eq!(this.selected_session.as_deref(), Some("newer"));
        });
    }

    #[gpui::test]
    fn native_folder_picker_blocks_initial_task_auto_selection(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = false;
            this.project_root = Some("/tmp/proj".into());
            this.choose_root_dialog(cx);
            this.apply_session_list(
                vec![summary("latest", "Latest task")],
                this.selection_generation,
                cx,
            );
            assert!(this.selected_session.is_none());
            assert!(this.loading_session.is_none());
        });
        cx.simulate_path_prompt_response(|_| None);
        cx.run_until_parked();
        assert!(!screen.update(cx, |this, _| this.root_picker_open));
    }

    #[gpui::test]
    fn test_second_picker_click_is_ignored(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = remote_folder_screen(cx);
        screen.update(cx, |this, cx| {
            this.popup.open(ChatPopup::Project, cx);
            this.choose_root_dialog(cx);
            let first = this.project_folder_dialog.clone().expect("folder dialog");
            assert!(!this.popup.is_open(&ChatPopup::Project));
            this.choose_root_dialog(cx);
            assert_eq!(this.project_folder_dialog.as_ref(), Some(&first));
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            this.set_visible(false, cx);
            assert!(this.project_folder_dialog.is_none());
        });
    }

    #[gpui::test]
    fn catalog_folder_picker_does_not_activate_runtime_or_replace_a_task_before_confirmation(
        cx: &mut TestAppContext,
    ) {
        let screen = remote_folder_screen(cx);
        screen.update(cx, |this, cx| {
            this.navigation_only = true;
            this.navigation_ready = true;
            this.draft = false;
            let generation = this.selection_generation;
            this.navigate(Destination::DraftNewProject, cx);
            assert!(this.navigation_only);
            assert!(!this.draft);
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert_eq!(this.selection_generation, generation);
            assert!(this.project_folder_dialog.is_some());
        });
    }

    #[gpui::test]
    fn stale_folder_selection_cannot_change_a_newer_navigation(cx: &mut TestAppContext) {
        let screen = remote_folder_screen(cx);
        let dialog = screen.update(cx, |this, cx| {
            this.choose_root_dialog(cx);
            this.project_folder_dialog.clone().unwrap()
        });
        screen.update(cx, |this, _| {
            this.begin_navigation();
            this.selected_session = Some("newer".into());
        });
        dialog.update(cx, |_, cx| {
            cx.emit(project_folder::FolderDialogEvent::Selected(
                crate::backend::SelectedProject {
                    project_root: "/stale".into(),
                    project: recent_root("/stale"),
                },
            ))
        });
        cx.run_until_parked();
        screen.update(cx, |this, _| {
            assert_eq!(this.selected_session.as_deref(), Some("newer"));
            assert!(!this.recent_roots.iter().any(|root| root.path == "/stale"));
        });
    }

    #[gpui::test]
    fn folder_picker_blocks_initial_auto_selection_and_stale_cancel_still_dismisses(
        cx: &mut TestAppContext,
    ) {
        let screen = remote_folder_screen(cx);
        let dialog = screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.draft = false;
            this.project_root = Some("/tmp/proj".into());
            this.choose_root_dialog(cx);
            this.apply_session_list(
                vec![summary("latest", "Latest task")],
                this.selection_generation,
                cx,
            );
            assert!(this.selected_session.is_none());
            assert!(this.loading_session.is_none());
            this.selection_generation += 1;
            this.project_folder_dialog.clone().unwrap()
        });
        dialog.update(cx, |_, cx| {
            cx.emit(project_folder::FolderDialogEvent::Cancelled)
        });
        cx.run_until_parked();
        assert!(screen.update(cx, |this, _| this.project_folder_dialog.is_none()));
    }

    #[gpui::test]
    fn test_escape_closes_root_menu(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.popup.open(ChatPopup::Project, cx);
            this.escape(cx);
            assert_eq!(this.popup.open_key(), None);
        });
    }

    #[gpui::test]
    fn test_idle_events_do_not_redraw(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let status = maple_agent::agent::AgentRuntimeStatus {
                running: true,
                project_root: None,
                model: None,
                active_runs: HashMap::new(),
            };
            assert!(
                !this.apply_service_event(AgentServiceEvent::RuntimeStatus(status.clone()), cx)
            );
            assert!(
                this.apply_service_event(AgentServiceEvent::SessionCreated(summary("s1", "A")), cx)
            );
            assert!(
                !this
                    .apply_service_event(AgentServiceEvent::SessionCreated(summary("s1", "A")), cx)
            );
            assert!(this.apply_service_event(
                AgentServiceEvent::SessionCreated(summary("s1", "A renamed")),
                cx
            ));
        });
    }

    #[gpui::test]
    fn test_timeline_index_tracks_items(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            assert_eq!(
                this.apply_timeline_item("s1", item("a", "message", Some("1")))
                    .into_index(),
                Some(0)
            );
            assert_eq!(
                this.apply_timeline_item("s1", item("b", "message", Some("2")))
                    .into_index(),
                Some(1)
            );
            assert_eq!(
                this.apply_timeline_item("s1", item("a", "message", Some("3")))
                    .into_index(),
                Some(0)
            );
            assert_eq!(this.timeline_index.get("a"), Some(&(0, 1)));
            assert_eq!(this.timeline_index.get("b"), Some(&(1, 0)));
            this.replace_timeline(vec![item("z", "message", Some("9"))]);
            assert_eq!(this.timeline_index.get("z"), Some(&(0, 0)));
            assert!(!this.timeline_index.contains_key("a"));
        });
    }

    #[gpui::test]
    fn test_attachments_requested_from_the_arriving_item(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut sent = user_item("u1", "see this");
            sent.input = Some(serde_json::json!({
                "attachments": [{"id": "att-1", "name": "a.png", "mimeType": "image/png", "size": 24, "executionPath": "/uploads/a.png"}]
            }));
            this.apply_incoming_item("s1", sent, cx);
            assert!(this.attachment_requests.contains("att-1"));
        });
    }

    #[gpui::test]
    fn generic_and_retired_attachments_never_request_image_bytes(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut sent = user_item("files", "");
            sent.input = Some(serde_json::json!({"attachments": [
                {"id":"archive", "name":"report.zip", "mimeType":"application/zip", "size":123, "executionPath":"/uploads/report.zip"},
                {"id":"retired", "name":"old.png", "mimeType":"image/unknown", "size":0, "executionPath":""}
            ]}));
            this.apply_incoming_item("s1", sent.clone(), cx);
            for _ in 0..3 { this.load_attachment_images_for(&sent, cx); }
            assert!(this.attachment_requests.is_empty());
            assert!(this.attachment_queue.is_empty());
            let derived = this.derived.get(&sent, 0);
            assert_eq!(derived.attachments.len(), 2);
            assert_eq!(derived.attachments[0].detail.as_ref(), "ZIP · 123 B");
            assert!(derived.attachments[1].unavailable);
        });
    }

    #[gpui::test]
    fn dropping_a_preparing_attachment_discards_its_late_copy(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let draft = DraftAttachment::for_test(999, "report.zip", true);
            let path = draft.staged.as_ref().unwrap().path.clone();
            this.finish_attachment_preparation(
                999,
                Ok((draft.staged.unwrap(), "application/zip".into(), 15, None)),
                cx,
            );
            assert!(this.draft_attachments.is_empty());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while path.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            assert!(!path.exists());
        });
    }

    #[test]
    fn test_diff_lines_stop_at_the_cap() {
        let tool = file_tool(
            "write",
            serde_json::json!({
                "path": "big.txt",
                "content": (0..1000).map(|n| n.to_string()).collect::<Vec<_>>().join("\n"),
            }),
        );
        let lines = diff_lines_for(&tool);
        assert_eq!(lines.len(), MAX_DIFF_LINES);
        assert_eq!(lines[0], (' ', SharedString::from("big.txt")));
        assert_eq!(lines[1], ('+', SharedString::from("0")));
    }

    /// The counts on a step come from the whole edit, not from the lines
    /// the display keeps.
    #[test]
    fn test_changed_line_counts_are_not_cut_at_the_display_cap() {
        let lines = |count: usize| {
            (0..count)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        let write = file_tool(
            "write",
            serde_json::json!({ "path": "big.txt", "content": lines(1000) }),
        );
        assert_eq!(diff_counts(&write), (1000, 0));

        let edit = file_tool(
            "edit",
            serde_json::json!({
                "path": "big.txt",
                "edits": [
                    { "oldText": lines(300), "newText": lines(2) },
                    { "oldText": "one", "newText": "one\ntwo" },
                ],
            }),
        );
        assert_eq!(diff_counts(&edit), (4, 301));
    }

    #[test]
    fn all_accepted_edit_input_shapes_contribute_the_same_diff() {
        let edit = serde_json::json!({"oldText": "old\nline", "newText": "new\nline\nvalue"});
        let expected = (3, 2);
        for edits in [
            serde_json::json!([edit.clone()]),
            edit.clone(),
            serde_json::Value::String(edit.to_string()),
        ] {
            let row = file_tool(
                "edit",
                serde_json::json!({"path": "file.txt", "edits": edits}),
            );
            assert_eq!(diff_counts(&row), expected);
        }
        let legacy = file_tool(
            "edit",
            serde_json::json!({
                "path": "file.txt",
                "oldText": "old\nline",
                "newText": "new\nline\nvalue"
            }),
        );
        assert_eq!(diff_counts(&legacy), expected);
        for edits in [
            serde_json::json!([{"oldText": "a", "newText": "A"}]),
            serde_json::json!({"oldText": "a", "newText": "A"}),
            serde_json::json!("[{\"oldText\":\"a\",\"newText\":\"A\"}]"),
        ] {
            let mixed = file_tool(
                "edit",
                serde_json::json!({
                    "path": "file.txt",
                    "edits": edits,
                    "oldText": "b",
                    "newText": "B"
                }),
            );
            // The legacy pair is a second replacement, never an alternative
            // that loses the structured `edits` already accepted by the host.
            assert_eq!(diff_counts(&mixed), (2, 2), "{edits}");
            assert_eq!(diff_lines_for(&mixed).len(), 5, "{edits}");
        }
        let mixed = file_tool(
            "edit",
            serde_json::json!({
                "path": "file.txt",
                "edits": [{"oldText": "a", "newText": "A"}],
                "oldText": "b",
                "newText": "B"
            }),
        );
        assert_eq!(
            diff_lines_for(&mixed),
            vec![
                (' ', "file.txt".into()),
                ('-', "a".into()),
                ('+', "A".into()),
                ('-', "b".into()),
                ('+', "B".into())
            ]
        );
        for edits in [serde_json::Value::Null, serde_json::json!("not valid JSON")] {
            let legacy = file_tool(
                "edit",
                serde_json::json!({
                    "path": "file.txt",
                    "edits": edits,
                    "oldText": "b",
                    "newText": "B"
                }),
            );
            assert_eq!(diff_counts(&legacy), (1, 1));
            assert_eq!(diff_lines_for(&legacy).len(), 3);
        }
        for edits in [
            serde_json::json!({"old_text": "ignored", "new_text": "also ignored"}),
            serde_json::Value::String(
                serde_json::json!({"old_text": "ignored", "new_text": "also ignored"}).to_string(),
            ),
        ] {
            let fallback = file_tool(
                "edit",
                serde_json::json!({
                    "path": "file.txt",
                    "edits": edits,
                    "oldText": "b",
                    "newText": "B"
                }),
            );
            // A malformed object is discarded on the top-level fallback.
            // Its snake_case fields are not accepted host edit entries.
            assert_eq!(diff_counts(&fallback), (1, 1));
            assert_eq!(
                diff_lines_for(&fallback),
                vec![' ', '-', '+']
                    .into_iter()
                    .zip(["file.txt", "b", "B"])
                    .map(|(sign, text)| (sign, text.into()))
                    .collect::<Vec<_>>()
            );
        }
        let unrelated = AgentTimelineItem {
            label: Some(maple_agent::agent::AgentTimelineLabel {
                kind: "tool".into(),
                name: Some("mcp.chart.export".into()),
                detail: None,
            }),
            input: Some(serde_json::json!({"path": "file.txt", "content": "not a file edit"})),
            ..item("mcp", "tool", None)
        };
        assert!(diff_lines_for(&unrelated).is_empty());
        assert_eq!(diff_counts(&unrelated), (0, 0));
    }

    #[test]
    fn test_markdown_cache_keys_on_revision() {
        // Unattached: every parse is inline.
        let cache = MarkdownCache::default();
        let first = cache.get("m", MarkdownKind::Body, 0, "hello");
        assert!(Arc::ptr_eq(
            &first,
            &cache.get("m", MarkdownKind::Body, 0, "hello")
        ));
        // Same length, new revision: parsed again.
        assert!(!Arc::ptr_eq(
            &first,
            &cache.get("m", MarkdownKind::Body, 1, "jello")
        ));
        // Kinds do not share entries.
        assert!(!Arc::ptr_eq(
            &first,
            &cache.get("m", MarkdownKind::ToolOutput, 0, "hello")
        ));
    }

    #[gpui::test]
    fn test_markdown_cache_parses_long_sources_in_the_background(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        // The helper builds an unattached screen; attach so parses spawn.
        screen.update(cx, |this, cx| {
            this.markdown_cache
                .attach(cx.entity().downgrade(), cx.to_async());
        });
        let long = "**bold** ".repeat(INLINE_PARSE_LIMIT / 4);
        let longer = format!("{long} more");
        let (provisional, coalesced) = screen.update(cx, |this, _cx| {
            // A short cold source parses inline and is final at once.
            this.markdown_cache.get("s", MarkdownKind::Body, 0, "hello");
            assert!(
                this.markdown_cache
                    .is_current("s", MarkdownKind::Body, 0, 5)
            );
            // A long cold source shows its raw text while the parse runs.
            let provisional = this.markdown_cache.get("m", MarkdownKind::Body, 0, &long);
            assert_eq!(provisional.blocks.len(), 1);
            assert!(
                this.markdown_cache
                    .is_current("m", MarkdownKind::Body, 0, long.len())
            );
            // A chunk that lands mid-parse is served the same document
            // instead of starting a second parse.
            let coalesced = this.markdown_cache.get("m", MarkdownKind::Body, 1, &longer);
            (provisional, coalesced)
        });
        assert!(Arc::ptr_eq(&provisional, &coalesced));
        cx.run_until_parked();
        screen.update(cx, |this, _cx| {
            // The parse landed for the source it started with; the newer
            // source parses on the next render, which asks again.
            assert!(
                this.markdown_cache
                    .is_current("m", MarkdownKind::Body, 0, long.len())
            );
            let parsed = this.markdown_cache.get("m", MarkdownKind::Body, 0, &long);
            assert!(!Arc::ptr_eq(&provisional, &parsed));
            assert!(!parsed.blocks.is_empty());
            let next = this.markdown_cache.get("m", MarkdownKind::Body, 1, &longer);
            assert!(
                Arc::ptr_eq(&parsed, &next),
                "the previous document stays up while the next parse runs"
            );
        });
        cx.run_until_parked();
        screen.update(cx, |this, _cx| {
            assert!(
                this.markdown_cache
                    .is_current("m", MarkdownKind::Body, 1, longer.len())
            );
        });
    }

    #[test]
    fn test_ordinal_bases_are_stable_and_spaced() {
        let cache = MarkdownCache::default();
        let a = cache.ordinal_for("a");
        let b = cache.ordinal_for("b");
        assert_eq!(cache.ordinal_for("a"), a);
        assert!(b >= a + ORDINAL_SPACING);
        cache.clear();
        assert_eq!(cache.ordinal_for("c"), a);
    }

    #[gpui::test]
    fn test_composer_change_updates_slash_entries(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let input = cx.new(|cx| TextInput::new("", cx));
        screen.update(cx, |this, cx| {
            assert!(!this.composer_has_text);
            input.update(cx, |input, cx| input.set_text("/co", cx));
            this.composer_changed(&input, cx);
            assert!(this.composer_has_text);
            assert_eq!(this.slash_entries.len(), 1);
            assert_eq!(this.slash_entries[0].name, "compact");
            input.update(cx, |input, cx| input.set_text("/compact now", cx));
            this.composer_changed(&input, cx);
            assert!(this.slash_entries.is_empty());
            input.update(cx, |input, cx| input.clear(cx));
            this.composer_changed(&input, cx);
            assert!(!this.composer_has_text);
        });
    }
    #[test]
    fn test_tool_label_title_strips_descriptive_detail() {
        // Known friendly labels drop the ": detail" part before the model
        // summary replaces the title.
        assert_eq!(tool_label_title("Terminal: cargo test"), "Terminal");
        assert_eq!(tool_label_title("Read file: src/main.rs"), "Read file");
        assert_eq!(tool_label_title("Web Search: rust async"), "Web Search");
        assert_eq!(tool_label_title("Terminal"), "Terminal");
        // Titles without a known label stay as-is: skill loads, generated
        // titles, and raw or extension-prefixed tool names.
        assert_eq!(
            tool_label_title("Loading skill: rust-error-handling"),
            "Loading skill: rust-error-handling"
        );
        assert_eq!(tool_label_title("Loaded skill: x"), "Loaded skill: x");
        assert_eq!(tool_label_title("developer: shell"), "developer: shell");
        assert_eq!(
            tool_label_title("todo write: one, two"),
            "todo write: one, two"
        );
    }

    #[gpui::test]
    fn test_switcher_lists_saved_roots_then_fresh_alphabetically(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.recent_roots = vec![recent_root("/z")];
            this.sessions = vec![
                summary_at("s1", "One", "/m"),
                summary_at("s2", "Two", "/a"),
                summary_at("s3", "Three", "/m"),
            ];
            this.sync_sidebar(cx);
            // Saved roots keep their order; roots only tasks know about append
            // alphabetically so their position never moves.
            assert_eq!(this.project_root_paths(cx), ["/z", "/a", "/m"]);
        });
    }

    /// Tasks split into the inbox sections: pinned tasks first, the
    /// active inbox, then the settled rest, each newest activity first.
    #[gpui::test]
    fn test_sections_split_pinned_active_and_settled(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut idle = summary_at("s1", "Idle", "/a");
            idle.updated_ms = 10;
            let mut newer = summary_at("s2", "Newer", "/a");
            newer.updated_ms = 20;
            this.sessions = vec![idle, newer];
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.set_pinned_tasks_for_test(vec!["s1".to_string()]);
            });
            this.active_runs
                .insert("s2".to_string(), "run-1".to_string());
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_pinned(cx), vec![0]);
            assert_eq!(this.sidebar_active(cx), vec![1]);
            assert_eq!(this.sidebar_settled(cx), Vec::<usize>::new());

            // A task with no live run and no unseen completion is active
            // until it is settled away by hand; reading it never settles it.
            this.active_runs.clear();
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.set_pinned_tasks_for_test(Vec::new());
            });
            this.settle_task("s1", cx);
            assert_eq!(this.sidebar_active(cx), vec![1]);
            assert_eq!(this.sidebar_settled(cx), vec![0]);

            // Sections read newest activity first.
            let mut older = summary_at("s3", "Older", "/b");
            older.updated_ms = 5;
            this.sessions.push(older);
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![1, 2]);
            assert_eq!(this.sidebar_settled(cx), vec![0]);
        });
    }

    /// A new task is a draft until its first message is sent: it stays
    /// out of the sidebar, then joins the active inbox once it lands.
    #[gpui::test]
    fn test_draft_tasks_stay_out_until_the_first_message(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentRunEvent;

        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut draft = summary_at("s1", "New task", "/a");
            draft.message_count = 0;
            this.sessions = vec![draft, summary_at("s2", "Real task", "/a")];
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![1]);
            assert!(this.sidebar_settled(cx).is_empty());
            // The draft's project still feeds the switcher.
            assert_eq!(this.project_root_paths(cx), ["/a"]);

            // A first run is visible before the cached count catches up.
            this.handle_run_event("s1", "run-1", AgentRunEvent::Started, cx);
            assert_eq!(this.sessions[0].message_count, 0);
            assert_eq!(this.sidebar_active(cx), vec![0, 1]);

            // The generated title arrives while that count is still zero.
            let mut named = this.sessions[0].clone();
            named.title = "First task".into();
            this.handle_run_event(
                "s1",
                "run-1",
                AgentRunEvent::SessionUpdated(named.clone()),
                cx,
            );
            assert_eq!(this.sidebar_active(cx), vec![0, 1]);

            // Completion refreshes the count before retiring the run.
            named.message_count = 2;
            this.handle_run_event("s1", "run-1", AgentRunEvent::SessionUpdated(named), cx);
            this.handle_run_event(
                "s1",
                "run-1",
                AgentRunEvent::Finished(maple_agent::agent::AgentRunTerminal::Completed),
                cx,
            );
            assert_eq!(this.sidebar_active(cx), vec![0, 1]);
        });
    }

    /// Each project heads its own tasks in its initial stable container
    /// order. Pinned tasks stay on top, archived ones stay in their own tail,
    /// and project headings provide the context for their task rows.
    #[gpui::test]
    fn test_project_grouping_keeps_container_order(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::SidebarView;
        use crate::ui::chat::sidebar::{SidebarEntry, SidebarSection};
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let at = |id, root, updated_ms| AgentSessionSummary {
                updated_ms,
                ..summary_at(id, id, root)
            };
            let mut archived = at("s5", "/a", 50);
            archived.state = AgentTaskState::Archived;
            this.sessions = vec![
                at("s1", "/a", 10),
                at("s2", "/b", 15),
                at("s3", "/a", 20),
                at("s4", "/b", 40),
                archived,
            ];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_pinned_tasks_for_test(vec!["s4".to_string()]);
                assert!(sidebar.show_metadata_for_test());
                sidebar.set_view(SidebarView::default(), cx);
                assert!(!sidebar.show_metadata_for_test());
                assert_eq!(sidebar.grouped_project_names(), ["a", "b"]);
                assert_eq!(sidebar.pinned_rows(), [3]);
                assert_eq!(sidebar.section_rows(SidebarSection::Project(1)), [1]);
                assert_eq!(sidebar.section_rows(SidebarSection::Project(0)), [2, 0]);
                assert_eq!(sidebar.archived_rows(), [4]);
                let task = |session| {
                    SidebarEntry::Task(crate::ui::chat::sidebar::SidebarTaskEntry {
                        session,
                        pinned: session == 3,
                        settled: false,
                        archived: false,
                    })
                };
                assert_eq!(
                    sidebar.entries(),
                    [
                        SidebarEntry::NewTask,
                        SidebarEntry::SectionLabel(SidebarSection::Pinned),
                        task(3),
                        SidebarEntry::ProjectsHeader,
                        SidebarEntry::SectionLabel(SidebarSection::Project(0)),
                        task(2),
                        task(0),
                        SidebarEntry::SectionLabel(SidebarSection::Project(1)),
                        task(1),
                        SidebarEntry::ArchivedHeader,
                    ]
                );
                sidebar.set_pinned_tasks_for_test(Vec::new());
                assert_eq!(sidebar.grouped_project_names(), ["a", "b"]);
                sidebar.set_pinned_tasks_for_test(vec!["s4".into()]);
                assert_eq!(sidebar.grouped_project_names(), ["a", "b"]);
            });
        });
    }

    /// Project headings supply task context; the flat list supplies it on
    /// each row, with pinned work above and archived work at the tail.
    #[gpui::test]
    fn test_project_and_list_grouping_choose_contextual_labels(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::{SidebarGroup, SidebarView};
        use crate::ui::chat::sidebar::{SidebarEntry, SidebarSection};
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.apply_recent_roots(vec![recent_root("/empty")], cx);
            this.sessions = vec![
                summary("s1", "One"),
                summary("s2", "Two"),
                summary("s3", "Three"),
            ];
            this.sessions[0].updated_ms = 1;
            this.sessions[1].updated_ms = 2;
            this.sessions[2].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(SidebarView::default(), cx);
                assert_eq!(sidebar.grouped_project_names(), ["empty", "proj"]);
                sidebar.set_filter_for_test("one", cx);
                assert_eq!(sidebar.grouped_project_names(), ["proj"]);
                sidebar.set_filter_for_test("", cx);
                assert!(!sidebar.show_metadata_for_test());
                sidebar.set_pinned_tasks_for_test(vec!["s1".into()]);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::List,
                        ..SidebarView::default()
                    },
                    cx,
                );
                assert_eq!(sidebar.section_rows(SidebarSection::List), [1]);
                assert_eq!(sidebar.pinned_rows(), [0]);
                assert!(sidebar.show_metadata_for_test());
                assert!(matches!(
                    sidebar.entries().last(),
                    Some(SidebarEntry::ArchivedHeader)
                ));
            });
        });
    }

    /// A folder folds its tasks and stays folded when the list rebuilds;
    /// the Projects header folds every group, never the pinned ones.
    #[gpui::test]
    fn test_folders_and_the_project_list_fold(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::SidebarView;
        use crate::ui::chat::sidebar::{SidebarEntry, SidebarSection};
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![
                summary_at("s1", "One", "/a"),
                summary_at("s2", "Two", "/b"),
                summary_at("s3", "Three", "/b"),
            ];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_pinned_tasks_for_test(vec!["s3".to_string()]);
                sidebar.set_view(SidebarView::default(), cx);
                sidebar.set_project_expanded("/a", Some(false), cx);
            });
            this.sessions.push(summary_at("s4", "Four", "/a"));
            this.sync_sidebar(cx);
            let tasks = |this: &ChatScreen, cx: &gpui::App| {
                this.sidebar
                    .read(cx)
                    .entries()
                    .iter()
                    .filter_map(|entry| match entry {
                        SidebarEntry::Task(task) => Some(task.session),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(tasks(this, cx), [2, 1]);
            assert!(
                this.sidebar
                    .read(cx)
                    .entries()
                    .contains(&SidebarEntry::SectionLabel(SidebarSection::Project(0)))
            );
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.set_projects_expanded(false, cx));
            assert_eq!(tasks(this, cx), [2]);
            assert!(
                !this.sidebar.read(cx).entries().iter().any(|entry| matches!(
                    entry,
                    SidebarEntry::SectionLabel(SidebarSection::Project(_)) | SidebarEntry::Empty(_)
                ))
            );
        });
    }

    /// Manual task ordering snapshots all visible sections and stays stable
    /// through activity changes; Last updated then restores activity order.
    #[gpui::test]
    fn test_manual_task_order_survives_activity_changes(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::{SidebarGroup, SidebarSort, SidebarView};
        use crate::ui::chat::sidebar::SidebarSection;
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let at = |id, updated_ms, created_ms| AgentSessionSummary {
                updated_ms,
                created_ms,
                ..summary(id, id)
            };
            let archived = |id, updated_ms, created_ms| AgentSessionSummary {
                state: AgentTaskState::Archived,
                ..at(id, updated_ms, created_ms)
            };
            this.sessions = vec![
                at("s1", 1, 3),
                at("s2", 2, 1),
                at("s3", 3, 2),
                at("s4", 1, 3),
                archived("s5", 4, 5),
                archived("s6", 5, 4),
                archived("s7", 4, 5),
                at("p1", 6, 8),
                at("p2", 6, 8),
                at("p3", 7, 7),
            ];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_pinned_tasks_for_test(vec!["p1".into(), "p2".into(), "p3".into()]);
                sidebar.set_archived_expanded(true, cx);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::List,
                        sort: SidebarSort::Updated,
                    },
                    cx,
                );
                assert_eq!(sidebar.section_rows(SidebarSection::List), [2, 1, 0, 3]);
                assert_eq!(sidebar.archived_rows(), [5, 4, 6]);
                assert_eq!(sidebar.pinned_rows(), [9, 7, 8]);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::List,
                        sort: SidebarSort::Manual,
                    },
                    cx,
                );
            });
            this.sessions[0].updated_ms = 100;
            this.sessions[4].updated_ms = 101;
            this.sessions[7].updated_ms = 102;
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                assert_eq!(sidebar.section_rows(SidebarSection::List), [2, 1, 0, 3]);
                assert_eq!(sidebar.archived_rows(), [5, 4, 6]);
                assert_eq!(sidebar.pinned_rows(), [9, 7, 8]);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::List,
                        sort: SidebarSort::Updated,
                    },
                    cx,
                );
                assert_eq!(sidebar.section_rows(SidebarSection::List), [0, 2, 1, 3]);
                assert_eq!(sidebar.archived_rows(), [4, 5, 6]);
                assert_eq!(sidebar.pinned_rows(), [7, 9, 8]);
            });
        });
    }

    /// Initial project order follows recent roots, then unseen roots by path,
    /// and later task activity leaves those container positions intact.
    #[gpui::test]
    fn test_projects_keep_initial_root_order_after_activity(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.apply_recent_roots(vec![recent_root("/z")], cx);
            this.sessions = vec![
                summary_at("s1", "One", "/b"),
                summary_at("s2", "Two", "/a"),
                summary_at("s3", "Three", "/z"),
            ];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx)
            });
            assert_eq!(
                this.sidebar.read(cx).grouped_project_names(),
                ["z", "a", "b"]
            );
            this.sessions[0].updated_ms = 100;
            this.sync_sidebar(cx);
            assert_eq!(
                this.sidebar.read(cx).grouped_project_names(),
                ["z", "a", "b"]
            );
        });
    }

    /// Folded folders still hold their tasks: folding every one, or a
    /// search that matches only inside a folded one, never claims the
    /// list is empty.
    #[gpui::test]
    fn test_folded_folders_are_not_an_empty_list(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::SidebarView;
        use crate::ui::chat::sidebar::{SidebarEmpty, SidebarEntry};
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "One", "/a"), summary_at("s2", "Two", "/b")];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                let empty = |sidebar: &crate::ui::chat::sidebar::Sidebar| {
                    sidebar.entries().iter().find_map(|entry| match entry {
                        SidebarEntry::Empty(reason) => Some(*reason),
                        _ => None,
                    })
                };
                sidebar.set_view(SidebarView::default(), cx);
                sidebar.set_project_expanded("/a", Some(false), cx);
                sidebar.set_project_expanded("/b", Some(false), cx);
                assert_eq!(empty(sidebar), None);
                sidebar.set_filter_for_test("two", cx);
                assert_eq!(empty(sidebar), None);
                sidebar.set_filter_for_test("nothing", cx);
                assert_eq!(empty(sidebar), Some(SidebarEmpty::NoMatches));
            });
        });
    }

    /// A settled task sits outside the active inbox until the runtime
    /// makes it active again, by a run or by hand.
    #[gpui::test]
    fn test_settling_a_task_moves_it_out_of_the_inbox(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "One", "/a")];
            this.completed_unread_sessions.insert("s1".to_string());
            this.settle_task("s1", cx);
            // The manual settle outranks the unseen completion...
            assert_eq!(this.sidebar_settled(cx), vec![0]);
            assert!(this.sidebar_active(cx).is_empty());
            // ...but a live run is activity: the runtime makes the task
            // active, and the running set covers the frame before its
            // updated record lands.
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);

            this.active_runs.clear();
            this.unsettle_task("s1", cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());
            // Reading the task (no live run, no unseen completion) leaves it
            // in the active inbox; only an explicit settle moves it out.
            this.completed_unread_sessions.clear();
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());
        });
    }

    /// The runtime's updated records move a row between Active and
    /// Settled and back, any number of times.
    #[gpui::test]
    fn test_state_records_move_a_task_back_and_forth(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());

            this.settle_task("s1", cx);
            assert_eq!(this.sidebar_settled(cx), vec![0]);
            assert!(this.sidebar_active(cx).is_empty());

            this.unsettle_task("s1", cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());
            this.settle_task("s1", cx);
            this.unsettle_task("s1", cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());
        });
    }

    /// The hover button steps a task one rung forward along active,
    /// settled, archived, deleted. The overflow menu reaches every later
    /// rung and comes back only to active: no settle or unsettle on an
    /// archived task, no pin on a settled one.
    #[gpui::test]
    fn test_task_ladder_actions_follow_the_rung(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![
                summary("s1", "Active"),
                summary("s2", "Settled"),
                summary("s3", "Archived"),
            ];
            this.sessions[2].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            this.settle_task("s2", cx);
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.set_archived_expanded(true, cx));
            let sidebar = this.sidebar.read(cx);

            assert_eq!(
                sidebar.row_step_label_for_test("s1").as_deref(),
                Some("Settle")
            );
            assert_eq!(
                sidebar.task_menu_labels_for_test("s1"),
                vec![
                    "Pin task",
                    "Rename task",
                    "Settle task",
                    "Archive task",
                    "Delete task"
                ]
            );

            assert_eq!(
                sidebar.row_step_label_for_test("s2").as_deref(),
                Some("Archive")
            );
            assert_eq!(
                sidebar.task_menu_labels_for_test("s2"),
                vec!["Rename task", "Reopen task", "Archive task", "Delete task"]
            );

            assert_eq!(
                sidebar.row_step_label_for_test("s3").as_deref(),
                Some("Delete")
            );
            assert_eq!(
                sidebar.task_menu_labels_for_test("s3"),
                vec!["Rename task", "Reopen task", "Delete task"]
            );
        });
    }

    /// The moves themselves: every move to another rung asks the runtime
    /// for that state, a move to the rung the task is on asks nothing,
    /// leaving active drops the pin at once, and delete asks the screen,
    /// which asks the user.
    #[gpui::test]
    fn test_ladder_moves_emit_the_right_events(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<SidebarEvent>::new()));
        screen.update(cx, |this, cx| {
            let sink = events.clone();
            cx.subscribe(&this.sidebar, move |_, _, event: &SidebarEvent, _| {
                // This presentation fixture uses synthetic task IDs; pin I/O
                // has separate account-backed tests. Observe ladder intents.
                if matches!(
                    event,
                    SidebarEvent::SetState { .. } | SidebarEvent::DeleteTask(_)
                ) {
                    sink.borrow_mut().push(event.clone());
                }
            })
            .detach();
            this.sessions = vec![
                summary("s1", "Active"),
                summary("s2", "Settled"),
                summary("s3", "Archived"),
            ];
            this.sessions[1].state = AgentTaskState::Settled;
            this.sessions[2].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.toggle_task_pin("s1", cx));
            assert_eq!(this.sidebar_pinned(cx), vec![0]);
        });
        let take = |cx: &mut TestAppContext| -> Vec<SidebarEvent> {
            cx.run_until_parked();
            std::mem::take(&mut *events.borrow_mut())
        };
        let move_task = |this: &mut ChatScreen, cx: &mut Context<ChatScreen>, id: &str, to| {
            this.sidebar.update(cx, |s, cx| s.move_task(id, to, cx));
        };
        let state_of = |emitted: &[SidebarEvent], id: &str, expected: AgentTaskState| {
            matches!(
                emitted,
                [SidebarEvent::SetState { session_id, state }] if session_id == id && *state == expected
            )
        };

        // Active -> settled asks for Settled and drops the pin now.
        screen.update(cx, |this, cx| {
            move_task(this, cx, "s1", TaskMove::Settled);
            assert!(this.sidebar_pinned(cx).is_empty());
        });
        let emitted = take(cx);
        assert!(
            state_of(&emitted, "s1", AgentTaskState::Settled),
            "{emitted:?}"
        );

        // Settled -> active asks for Active.
        screen.update(cx, |this, cx| move_task(this, cx, "s2", TaskMove::Active));
        let emitted = take(cx);
        assert!(
            state_of(&emitted, "s2", AgentTaskState::Active),
            "{emitted:?}"
        );

        // Any rung -> archived asks for Archived.
        for id in ["s1", "s2"] {
            screen.update(cx, |this, cx| move_task(this, cx, id, TaskMove::Archived));
            let emitted = take(cx);
            assert!(
                state_of(&emitted, id, AgentTaskState::Archived),
                "{emitted:?}"
            );
        }

        // Archived -> active asks for Active.
        screen.update(cx, |this, cx| move_task(this, cx, "s3", TaskMove::Active));
        let emitted = take(cx);
        assert!(
            state_of(&emitted, "s3", AgentTaskState::Active),
            "{emitted:?}"
        );

        // The rung a task is on already asks nothing.
        screen.update(cx, |this, cx| {
            move_task(this, cx, "s1", TaskMove::Active);
            move_task(this, cx, "s2", TaskMove::Settled);
            move_task(this, cx, "s3", TaskMove::Archived);
        });
        assert!(take(cx).is_empty());

        // Any rung -> deleted asks the screen, which asks the user.
        for id in ["s1", "s2", "s3"] {
            screen.update(cx, |this, cx| move_task(this, cx, id, TaskMove::Deleted));
            let emitted = take(cx);
            assert!(
                matches!(emitted.as_slice(), [SidebarEvent::DeleteTask(got)] if got == id),
                "{emitted:?}"
            );
            screen.update(cx, |this, _cx| {
                assert_eq!(
                    this.confirm,
                    Some(dialogs::ConfirmDialog::DeleteTask(id.to_string()))
                );
                this.confirm = None;
            });
        }
    }

    /// The runtime bumps a session's update time when its state changes,
    /// so once its record lands a reopened task sits at the top of
    /// Active, above other recent activity.
    #[gpui::test]
    fn test_reopened_task_lands_on_top_of_active(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Newer"), summary("s2", "Old")];
            this.sessions[0].updated_ms = 10;
            this.sessions[1].state = AgentTaskState::Archived;
            this.sync_sidebar(cx);
            assert_eq!(this.archived_indices(cx), vec![1]);

            this.sidebar
                .update(cx, |s, cx| s.move_task("s2", TaskMove::Active, cx));
            let mut session = summary("s2", "Old");
            session.updated_ms = 20;
            assert!(this.apply_service_event(
                AgentServiceEvent::SessionUpdated {
                    session_id: "s2".to_string(),
                    run_id: None,
                    session,
                },
                cx
            ));
            assert!(this.archived_indices(cx).is_empty());
            assert!(this.sidebar_settled(cx).is_empty());
            assert_eq!(this.sidebar_active(cx), vec![1, 0]);
        });
    }

    /// Escape closes the confirmation without acting; accepting runs the
    /// step the dialog stands for.
    #[gpui::test]
    fn test_confirm_dialog_cancels_and_accepts(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.request_delete_task("s1", cx);
            assert!(this.confirm.is_some());
            this.escape(cx);
            assert!(this.confirm.is_none());
            assert_eq!(this.sessions.len(), 1);

            // Accepting dispatches on the dialog kind: a root removal
            // reaches archive_root, which refuses mid-selection.
            this.root_selecting = true;
            this.request_remove_root("/tmp/proj", cx);
            this.accept_confirm(cx);
            assert!(this.confirm.is_none());
            assert!(this.notice.is_some());
        });
    }

    /// Pinned is a view of active work: settling a pinned task drops
    /// the pin so the task really moves to Settled, and it does not come
    /// back pinned when it is reopened.
    #[gpui::test]
    fn test_settling_a_pinned_task_unpins_it(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One"), summary("s2", "Two")];
            this.sync_sidebar(cx);
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.toggle_task_pin("s1", cx));
            assert_eq!(this.sidebar_pinned(cx), vec![0]);
            assert_eq!(
                this.sidebar
                    .read(cx)
                    .row_step_label_for_test("s1")
                    .as_deref(),
                Some("Settle")
            );

            // The pin drops at once; the row moves when the runtime's
            // record lands.
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.move_task("s1", TaskMove::Settled, cx)
            });
            assert!(this.sidebar_pinned(cx).is_empty());
            assert_eq!(this.sidebar_active(cx), vec![0, 1]);
            this.settle_task("s1", cx);
            assert_eq!(this.sidebar_settled(cx), vec![0]);
            assert_eq!(this.sidebar_active(cx), vec![1]);
            assert_eq!(
                this.sidebar
                    .read(cx)
                    .row_step_label_for_test("s1")
                    .as_deref(),
                Some("Archive")
            );

            this.unsettle_task("s1", cx);
            assert!(this.sidebar_pinned(cx).is_empty());
            assert_eq!(this.sidebar_active(cx), vec![0, 1]);
        });
    }

    #[gpui::test]
    fn task_selection_survives_filters_and_browse_restoration(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![
                summary_at("s1", "Match one", "/work/one"),
                summary_at("s2", "Other", "/work/two"),
                summary_at("s3", "Match three", "/work/three"),
            ];
            this.sync_sidebar(cx);
            let key = |id: &str| crate::settings::SidebarItemKey {
                computer: None,
                id: id.into(),
            };
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.select_task_target_for_test(Arc::new(key("s1")), false, cx);
                sidebar.select_task_target_for_test(Arc::new(key("s2")), false, cx);
            });
            assert_eq!(
                this.sidebar.read(cx).selected_task_targets(),
                vec![key("s1"), key("s2")]
            );

            // s2 holds the range anchor but the filter hides it. A hidden
            // anchor falls back to a single toggle and must not drop s2.
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_filter_for_test("match", cx);
                sidebar.select_task_target_for_test(Arc::new(key("s3")), true, cx);
            });
            assert_eq!(
                this.sidebar.read(cx).selected_task_targets(),
                vec![key("s1"), key("s2"), key("s3")]
            );
            let saved = this.sidebar_browse_state(cx);
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.clear_task_selection(cx));
            assert!(this.sidebar.read(cx).selected_task_targets().is_empty());
            this.restore_sidebar_browse_state(saved, cx);
            assert_eq!(
                this.sidebar.read(cx).selected_task_targets(),
                vec![key("s1"), key("s2"), key("s3")]
            );

            this.sidebar
                .update(cx, |sidebar, cx| sidebar.forget_tasks(&["s1".into()], cx));
            assert_eq!(
                this.sidebar.read(cx).selected_task_targets(),
                vec![key("s2"), key("s3")]
            );
        });
    }

    /// Deleting asks first; the confirmation names the task.
    #[gpui::test]
    fn test_delete_task_asks_before_it_runs(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.request_delete_task("s1", cx);
            assert_eq!(
                this.confirm,
                Some(dialogs::ConfirmDialog::DeleteTask("s1".to_string()))
            );
            assert_eq!(this.sessions.len(), 1);
        });
    }

    /// Once the backend has deleted a task, the row leaves every section
    /// and a deleted selection moves to the newest live task in its root.
    #[gpui::test]
    fn test_remove_session_drops_the_row_and_moves_the_selection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One"), summary("s2", "Two")];
            this.completed_unread_sessions.insert("s1".to_string());
            this.failed_unread_sessions.insert("s1".to_string());
            this.sync_sidebar(cx);
            this.settle_task("s1", cx);
            assert_eq!(this.sidebar_settled(cx), vec![0]);

            this.remove_session("s1", cx);
            assert_eq!(
                this.sessions
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>(),
                vec!["s2"]
            );
            // The next task loads asynchronously; the old selection is gone.
            assert!(this.selected_session.is_none());
            assert_eq!(this.loading_session.as_deref(), Some("s2"));
            assert!(!this.completed_unread_sessions.contains("s1"));
            assert!(!this.failed_unread_sessions.contains("s1"));
            assert!(this.sidebar_settled(cx).is_empty());
            assert_eq!(this.sidebar_active(cx), vec![0]);

            // Removing a task the list no longer has is a no-op.
            this.remove_session("s1", cx);
            assert_eq!(this.sessions.len(), 1);
        });
    }

    /// The clicked row lights up at once, before its snapshot lands, and gives
    /// the highlight back if that open fails or is superseded.
    #[gpui::test]
    fn test_opening_a_task_moves_the_sidebar_highlight_at_once(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One"), summary("s2", "Two")];
            this.selected_session = Some("s1".to_string());
            this.sync_sidebar(cx);
            let highlighted = |this: &ChatScreen, cx: &gpui::App| {
                this.sidebar.read(cx).selected_for_test().map(str::to_owned)
            };
            assert_eq!(highlighted(this, cx).as_deref(), Some("s1"));

            this.select_session("s2", cx);
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert_eq!(highlighted(this, cx).as_deref(), Some("s2"));
            // An unrelated sidebar update while it opens keeps the highlight.
            this.sync_sidebar(cx);
            assert_eq!(highlighted(this, cx).as_deref(), Some("s2"));

            this.begin_navigation();
            this.sync_sidebar(cx);
            assert_eq!(highlighted(this, cx).as_deref(), Some("s1"));

            this.select_session("s2", cx);
            this.finish_loading("s2");
            this.sync_sidebar_selection(cx);
            assert_eq!(highlighted(this, cx).as_deref(), Some("s1"));
        });
    }

    /// A run on a settled task shows it active from the start: the
    /// running set covers the first frame, the runtime's record keeps it
    /// there, and finishing leaves it active with its unread marker.
    #[gpui::test]
    fn test_a_run_shows_a_settled_task_active(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = None;
            this.sessions = vec![summary("s1", "One")];
            this.settle_task("s1", cx);
            assert_eq!(this.sidebar_settled(cx), vec![0]);
            assert!(this.sidebar_active(cx).is_empty());

            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Started,
                cx,
            );
            assert_eq!(this.sidebar_active(cx), vec![0]);

            // The runtime's record arrives while the run works.
            this.unsettle_task("s1", cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);

            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert_eq!(this.sidebar_active(cx), vec![0]);
            assert!(this.sidebar_settled(cx).is_empty());
            assert!(this.completed_unread_sessions.contains("s1"));
        });
    }

    /// The task menu takes the keyboard: arrows walk it and Enter runs
    /// the highlighted action. Under Application Vim, j and k walk it too.
    #[gpui::test]
    fn test_keyboard_drives_the_task_menu(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| sidebar.open_task_menu_for_test("s1", cx));
        cx.run_until_parked();
        // Pin comes first; Rename follows it.
        cx.simulate_keystrokes("down down enter");
        assert!(matches!(
            sidebar.update(cx, |sidebar, _| sidebar.rename_target()),
            Some(RenameTarget::Task(ref target)) if target == "s1"
        ));
        assert!(sidebar.update(cx, |sidebar, _| sidebar.task_menu().is_none()));

        chat.update(cx, |this, cx| {
            this.cancel_rename(cx);
            this.set_application_vim_enabled(true, cx);
        });
        sidebar.update(cx, |sidebar, cx| sidebar.open_task_menu_for_test("s1", cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("j j");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.popup_highlight()),
            Some("rename-task-s1".into())
        );
        cx.simulate_keystrokes("k");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.popup_highlight()),
            Some("pin-task-s1".into())
        );
    }

    /// Choosing any task-menu item closes the menu: a ladder move and a
    /// pin toggle alike.
    #[gpui::test]
    fn test_task_menu_closes_after_an_item_runs(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let pick = |cx: &mut gpui::VisualTestContext, keys: &str| {
            sidebar.update(cx, |sidebar, cx| sidebar.open_task_menu_for_test("s1", cx));
            cx.run_until_parked();
            cx.simulate_keystrokes(keys);
            assert!(sidebar.update(cx, |sidebar, _| sidebar.task_menu().is_none()));
        };
        // Rows: Pin, Rename | Settle, Archive | Delete; separators are skipped.
        pick(cx, "down down down enter");
        // Rows: Rename, Reopen, Archive, Delete.
        chat.update(cx, |this, cx| this.settle_task("s1", cx));
        pick(cx, "down down enter");
        chat.update(cx, |this, cx| this.unsettle_task("s1", cx));
        pick(cx, "down enter");
        assert_eq!(chat.update(cx, |this, cx| this.sidebar_pinned(cx)), vec![0]);
    }

    /// Application Vim opens View options from the Projects header and
    /// its arrows, j and Enter pick a grouping in a submenu.
    #[gpui::test]
    fn test_application_vim_drives_the_view_menu(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::SidebarGroup;
        use crate::ui::chat::navigation::{ChatRegion, SidebarTarget};
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "One", "/a")];
            this.sync_sidebar(cx);
            this.set_application_vim_enabled(true, cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        cx.update(|window, app| {
            chat.update(app, |this, cx| {
                this.focus_application_vim(window, cx);
                this.application_vim.region = ChatRegion::Sidebar;
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.vim_select(SidebarTarget::Projects, cx);
                });
            });
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(open_menu(&chat, cx), "View");
        // Enter on the header opens View options; Right enters Group by.
        cx.simulate_keystrokes("j right");
        assert!(sidebar.update(cx, |sidebar, _| sidebar.view_submenu_open()));
        cx.simulate_keystrokes("left");
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.view_submenu_open()));
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.popup_highlight()),
            Some("sidebar-group".into())
        );
        cx.simulate_keystrokes("right j enter");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.view().group),
            SidebarGroup::Status
        );
        assert_eq!(open_menu(&chat, cx), "");
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.view_submenu_open()));
        chat.update(cx, |this, cx| {
            this.set_computers(identical_path_project_catalog(), cx)
        });
        sidebar.update(cx, |sidebar, cx| {
            sidebar.vim_select(SidebarTarget::Projects, cx)
        });
        cx.simulate_keystrokes("enter");
        assert_eq!(open_menu(&chat, cx), "View");
        cx.simulate_keystrokes("j right k enter");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.view().group),
            SidebarGroup::Connection
        );
        assert_eq!(open_menu(&chat, cx), "");
    }

    /// Sidebar exposes Group tasks by and Sort tasks by. Picking a choice
    /// closes the submenu chain and preserves the independent preference.
    #[gpui::test]
    fn test_sidebar_menu_selects_grouping_and_task_order(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::{SidebarGroup, SidebarSort};
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let view =
            |cx: &mut gpui::VisualTestContext| sidebar.update(cx, |sidebar, _| sidebar.view());
        let closed = |cx: &mut gpui::VisualTestContext| {
            assert_eq!(open_menu(&chat, cx), "");
            assert!(!sidebar.update(cx, |sidebar, _| sidebar.view_submenu_open()));
        };
        press(cx, "view-options");
        assert_eq!(open_menu(&chat, cx), "View");
        assert!(cx.debug_bounds("sidebar-group").is_some());
        assert!(cx.debug_bounds("sidebar-sort").is_some());
        press(cx, "sidebar-sort");
        assert!(cx.debug_bounds("sort-updated").is_some());
        assert!(cx.debug_bounds("sort-manual").is_some());
        press(cx, "sort-manual");
        assert_eq!(view(cx).sort, SidebarSort::Manual);
        closed(cx);
        // Manual sort saves its order to this fixture's dead backend. Let the
        // refusal land here, not while a later menu is open.
        wait_until(&chat, cx, "refused order save", |this| {
            this.notice.is_some()
        });
        chat.update(cx, |this, cx| {
            this.notice = None;
            cx.notify();
        });
        for (selector, group) in [
            ("group-project", SidebarGroup::Project),
            ("group-status", SidebarGroup::Status),
            ("group-list", SidebarGroup::List),
        ] {
            press(cx, "view-options");
            press(cx, "sidebar-group");
            assert!(cx.debug_bounds("group-project").is_some());
            assert!(cx.debug_bounds("group-status").is_some());
            assert!(cx.debug_bounds("group-list").is_some());
            assert!(cx.debug_bounds("group-connection").is_none());
            press(cx, selector);
            assert_eq!(view(cx).group, group);
            assert_eq!(view(cx).sort, SidebarSort::Manual);
            closed(cx);
        }
        assert!(sidebar.update(cx, |sidebar, _| {
            sidebar
                .entries()
                .contains(&crate::ui::chat::sidebar::SidebarEntry::ProjectsHeader)
                && sidebar.section_rows(crate::ui::chat::sidebar::SidebarSection::List) == [0]
        }));
        press(cx, "view-options");
        press(cx, "sidebar-sort");
        press(cx, "sort-updated");
        assert_eq!(view(cx).group, SidebarGroup::List);
        assert_eq!(view(cx).sort, SidebarSort::Updated);
        closed(cx);
        chat.update(cx, |this, cx| {
            this.set_computers(identical_path_project_catalog(), cx)
        });
        press(cx, "view-options");
        press(cx, "sidebar-group");
        assert!(cx.debug_bounds("group-connection").is_some());
        press(cx, "group-connection");
        assert_eq!(view(cx).group, SidebarGroup::Connection);
        assert_eq!(view(cx).sort, SidebarSort::Updated);
        closed(cx);
    }

    #[gpui::test]
    fn new_project_computer_menu_opens_right_in_a_scoped_project(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.set_computers(identical_path_project_catalog(), cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_project_filter(Some("/tmp/proj".into()), cx);
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = events.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                observed.borrow_mut().push(event.clone());
            })
        });
        press(cx, "new-project");
        assert!(
            cx.debug_bounds("new-project-local").unwrap().left()
                >= cx.debug_bounds("new-project").unwrap().left(),
            "the computer chooser opens toward the main pane"
        );
        assert!(cx.debug_bounds("new-project-east").is_some());
        cx.simulate_keystrokes("down down enter");
        assert!(events.borrow().iter().any(|event| matches!(
            event,
            SidebarEvent::Navigate(request)
                if request.computer.as_deref() == Some("east")
                    && request.destination == Destination::NewProject
        )));
    }

    /// A folder header's menu opens from its "…" button,
    /// and its compose button starts a task in that project.
    #[gpui::test]
    fn test_a_folder_header_offers_its_project_actions(cx: &mut TestAppContext) {
        use crate::settings::SidebarView;
        use crate::ui::chat::computers::Destination;
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = events.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                observed.borrow_mut().push(event.clone());
            })
        });
        press(cx, "menu-project-/tmp/proj");
        assert_eq!(open_menu(&chat, cx), "ProjectMenu(/tmp/proj)");
        assert!(
            cx.debug_bounds("rename-project-/tmp/proj").unwrap().left()
                >= cx.debug_bounds("menu-project-/tmp/proj").unwrap().left(),
            "project actions leave the sidebar to the left of the menu"
        );
        press(cx, "menu-project-/tmp/proj");
        assert_eq!(open_menu(&chat, cx), "");
        press(cx, "new-task-in-/tmp/proj");
        assert!(events.borrow().iter().any(|event| matches!(
            event,
            SidebarEvent::Navigate(request)
                if request.destination == Destination::DraftProject("/tmp/proj".into())
        )));
    }

    #[gpui::test]
    fn test_folder_context_menu_survives_zero_distance_scroll(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = (0..100)
                .map(|ix| summary(&format!("s{ix}"), "Task"))
                .collect();
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let header = cx.debug_bounds("folder-/tmp/proj").expect("folder header");
        let at = gpui::point(header.left() + px(60.), header.center().y);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        cx.run_until_parked();
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(open_menu(&chat, cx), "ProjectMenu(/tmp/proj)");
        assert!(cx.debug_bounds("rename-project-/tmp/proj").is_some());
        let wheel_at = gpui::point(header.left() + px(2.), at.y);
        cx.simulate_mouse_move(wheel_at, None, gpui::Modifiers::default());
        cx.run_until_parked();
        let before = sidebar.update(cx, |sidebar, _| sidebar.list().logical_scroll_top());
        cx.simulate_event(gpui::ScrollEvent {
            // Outside the panel so the wheel event reaches the list.
            position: wheel_at,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(0.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(open_menu(&chat, cx), "ProjectMenu(/tmp/proj)");
        sidebar.update(cx, |sidebar, _| {
            let after = sidebar.list().logical_scroll_top();
            assert_eq!(
                (before.item_ix, before.offset_in_item),
                (after.item_ix, after.offset_in_item)
            );
            assert!(
                !sidebar.section_hover_is_clear_for_test(),
                "a stationary wheel preserves heading hover"
            );
        });
        press(cx, "rename-project-/tmp/proj");
        assert!(cx.debug_bounds("rename-field").is_some());
        cx.simulate_keystrokes("escape");
    }

    /// Clicking a heading keeps its hover through both fold directions.
    #[gpui::test]
    fn test_section_chevrons_keep_heading_hover_after_folding(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            let mut archived = summary("archived", "Archived task");
            archived.state = AgentTaskState::Archived;
            this.sessions = vec![
                summary("pinned", "Pinned task"),
                summary("s1", "One"),
                archived,
            ];
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx);
                sidebar.set_pinned_tasks_for_test(vec!["pinned".into()]);
                sidebar.set_archived_expanded(true, cx);
            });
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        for heading in [
            "projects-header",
            "section-toggle-pinned",
            "archived-toggle",
            "folder-/tmp/proj",
        ] {
            for _ in 0..2 {
                press(cx, heading);
                assert!(
                    !sidebar.update(cx, |sidebar, _| sidebar.section_hover_is_clear_for_test()),
                    "{heading}"
                );
            }
        }
    }

    /// Activity, filtering and folding invalidate a stationary pointer's
    /// old row index instead of assigning its hover to the rebuilt entry.
    #[gpui::test]
    fn test_section_chevrons_clear_on_stationary_rebuilds(cx: &mut TestAppContext) {
        use crate::settings::SidebarView;
        let (chat, cx) = chat_window(cx, |this, cx| {
            let mut one = summary_at("s1", "One", "/a");
            one.updated_ms = 1;
            let mut two = summary_at("s2", "Two", "/b");
            two.updated_ms = 2;
            this.sessions = vec![one, two];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        for change in ["activity", "filter", "fold"] {
            cx.simulate_mouse_move(
                gpui::point(px(600.), px(400.)),
                None,
                gpui::Modifiers::default(),
            );
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let row = cx.debug_bounds("session-s1").expect("task row");
            cx.simulate_mouse_move(row.center(), None, gpui::Modifiers::default());
            cx.run_until_parked();
            sidebar.update(cx, |sidebar, _| {
                assert!(!sidebar.section_hover_is_clear_for_test());
            });
            match change {
                "activity" => chat.update(cx, |this, cx| {
                    this.sessions[0].updated_ms = 3;
                    this.sync_sidebar(cx);
                }),
                "filter" => sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_filter_for_test("One", cx);
                    cx.notify();
                }),
                "fold" => sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_project_expanded("/a", Some(false), cx);
                }),
                _ => unreachable!(),
            }
            // No mouse move between the structural change and these checks.
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            sidebar.update(cx, |sidebar, _| {
                assert!(
                    sidebar.section_hover_is_clear_for_test(),
                    "{change} clears both fields"
                );
            });
        }
    }

    /// Wheel scroll and programmatic reveals never leave hover on a row
    /// that moved away from the pointer, without a pointer move to repair
    /// it: hover is clear, or gpui has moved it to the row now under the
    /// pointer.
    #[gpui::test]
    fn test_section_chevrons_clear_on_stationary_scrolls(cx: &mut TestAppContext) {
        use crate::ui::chat::navigation::SidebarTarget;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = std::iter::once(summary("pinned", "Pinned task"))
                .chain((0..100).map(|n| summary(&format!("s{n}"), &format!("Task {n}"))))
                .collect();
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.set_pinned_tasks_for_test(vec!["pinned".into()]);
            });
            this.sync_sidebar(cx);
            this.set_application_vim_enabled(true, cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        for scroll in ["wheel", "reveal", "vim"] {
            sidebar.update(cx, |sidebar, cx| sidebar.reveal_row(0, cx));
            cx.simulate_mouse_move(
                gpui::point(px(600.), px(400.)),
                None,
                gpui::Modifiers::default(),
            );
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let row = cx.debug_bounds("session-pinned").expect("pinned row");
            let pointer = row.center();
            cx.simulate_mouse_move(pointer, None, gpui::Modifiers::default());
            cx.run_until_parked();
            let before = sidebar.update(cx, |sidebar, _| {
                assert!(!sidebar.section_hover_is_clear_for_test());
                sidebar.list().logical_scroll_top()
            });
            match scroll {
                "wheel" => cx.simulate_event(gpui::ScrollEvent {
                    position: pointer,
                    delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-20.))),
                    ..Default::default()
                }),
                "reveal" => sidebar.update(cx, |sidebar, cx| {
                    sidebar.reveal_row(sidebar.entries().len() - 1, cx);
                }),
                "vim" => sidebar.update(cx, |sidebar, cx| {
                    sidebar.vim_select(SidebarTarget::Task("s99".into()), cx);
                    sidebar.vim_reveal(cx);
                }),
                _ => unreachable!(),
            }
            // No mouse move between scrolling and checking the state.
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            sidebar.update(cx, |sidebar, _| {
                let after = sidebar.list().logical_scroll_top();
                assert_ne!(
                    (before.item_ix, before.offset_in_item),
                    (after.item_ix, after.offset_in_item),
                    "{scroll} moved the list"
                );
                assert!(
                    sidebar.hover_is_current_for_test(pointer),
                    "{scroll} leaves no stale hover"
                );
            });
        }
    }

    /// Application Vim walks the visible rows in order under folder
    /// grouping, headers included; h and l fold a folder.
    #[gpui::test]
    fn test_application_vim_walks_folder_groups(cx: &mut TestAppContext) {
        use crate::settings::SidebarView;
        use crate::ui::chat::navigation::SidebarTarget;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![
                AgentSessionSummary {
                    updated_ms: 1,
                    ..summary_at("s1", "One", "/a")
                },
                AgentSessionSummary {
                    updated_ms: 2,
                    ..summary_at("s2", "Two", "/b")
                },
                summary_at("s3", "Three", "/a"),
            ];
            this.sync_sidebar(cx);
            this.set_application_vim_enabled(true, cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let mut walked = Vec::new();
        sidebar.update(cx, |sidebar, cx| {
            sidebar.vim_edge(true, cx);
            loop {
                walked.push(sidebar.vim_selected().cloned().unwrap());
                if walked.len() > 8 || !sidebar.vim_move(1, 1, cx) {
                    break;
                }
                if sidebar.vim_selected() == walked.last() {
                    break;
                }
            }
        });
        let task = |id: &str| SidebarTarget::Task(id.into());
        assert_eq!(
            walked,
            [
                SidebarTarget::NewTask,
                SidebarTarget::Projects,
                SidebarTarget::Project("/a".into()),
                task("s1"),
                task("s3"),
                SidebarTarget::Project("/b".into()),
                task("s2"),
            ]
        );
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s3".into());
            this.sync_sidebar_selection(cx);
            assert_eq!(
                this.task_step_target(1, cx)
                    .map(|(_, request)| request.destination),
                Some(crate::ui::chat::computers::Destination::Task("s2".into()))
            );
        });
        sidebar.update(cx, |sidebar, cx| {
            sidebar.vim_select(SidebarTarget::Project("/a".into()), cx);
            sidebar.vim_set_expanded(false, cx);
            assert!(!sidebar.vim_targets_for_test().contains(&task("s1")));
            sidebar.vim_set_expanded(true, cx);
            assert!(sidebar.vim_targets_for_test().contains(&task("s1")));
        });
    }

    /// Every computer has its own Chat and sidebar, and the window swaps
    /// them. Application Vim's row is window browsing: a task opened on
    /// another computer stays the selected row there, also on a return
    /// visit, and the keys reach the Chat swapped in.
    #[gpui::test]
    fn test_application_vim_row_follows_a_task_opened_on_another_computer(cx: &mut TestAppContext) {
        use super::super::computers::{Destination, Navigate};
        use super::super::navigation::{ChatRegion, SidebarTarget};
        use std::cell::RefCell;
        use std::rc::Rc;
        struct Shell {
            chat: Entity<ChatScreen>,
        }
        impl Render for Shell {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(1200.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.chat.clone())
            }
        }
        cx.executor().allow_parking();
        let (here, there) = {
            let _guard = SETTINGS_LOCK.lock();
            (
                crate::backend::AgentBackend::for_test("http://127.0.0.1:9".into(), String::new())
                    .expect("backend"),
                crate::backend::AgentBackend::for_remote_test("peer").expect("backend"),
            )
        };
        let requests = Rc::new(RefCell::new(Vec::new()));
        cx.update(crate::desktop::register_key_bindings);
        let mut screen = |backend, task: &str, root: &str| {
            let seen = requests.clone();
            let chat = cx.new(|cx| {
                let _guard = SETTINGS_LOCK.lock();
                let mut chat = ChatScreen::new_without_start(Arc::new(backend), "user".into(), cx);
                chat.booting = false;
                chat.trust_prompts = false;
                chat.sidebar
                    .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
                chat.sessions = vec![summary_at(task, task, root)];
                chat.sync_sidebar(cx);
                chat.set_application_vim_enabled(true, cx);
                chat
            });
            cx.update(|cx| {
                cx.subscribe(&chat, move |_, request: &Navigate, _| {
                    seen.borrow_mut().push(request.clone());
                })
                .detach();
            });
            chat
        };
        let local = screen(here, "here", "/a");
        let peer = screen(there, "there", "/b");
        let computers = vec![
            local.read_with(cx, |chat, cx| {
                chat.computer_snapshot("This computer".into(), cx)
            }),
            peer.read_with(cx, |chat, cx| chat.computer_snapshot("Peer".into(), cx)),
        ];
        let computers = Arc::new(computers);
        for chat in [&local, &peer] {
            chat.update(cx, |chat, cx| {
                set_computer_snapshots(chat, computers.clone(), cx)
            });
        }
        let (shell, cx) = cx.add_window_view(|_, _| Shell {
            chat: local.clone(),
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        // Put Application Vim on another computer's task row and press
        // Enter, then swap Chats the way the desktop does.
        let mut open = |from: &Entity<ChatScreen>, to: &Entity<ChatScreen>, row: Navigate| {
            cx.update(|window, cx| {
                from.update(cx, |chat, cx| {
                    chat.select_sidebar_from_pointer(
                        SidebarTarget::Computer(row.clone()),
                        window,
                        cx,
                    )
                })
            });
            cx.simulate_keystrokes("enter");
            assert_eq!(
                requests.borrow_mut().drain(..).collect::<Vec<_>>(),
                std::slice::from_ref(&row)
            );
            let browse = from.update(cx, |chat, cx| chat.sidebar_browse_state(cx));
            from.update(cx, |chat, cx| chat.set_visible(false, cx));
            shell.update(cx, |shell, cx| {
                shell.chat = to.clone();
                cx.notify();
            });
            to.update(cx, |chat, cx| {
                chat.set_visible(true, cx);
                chat.restore_sidebar_browse_state(browse, cx);
                chat.navigate(row.destination, cx);
            });
            cx.run_until_parked();
        };
        let task = |computer: Option<&str>, id: &str| Navigate {
            computer: computer.map(str::to_owned),
            destination: Destination::Task(id.into()),
        };
        open(&local, &peer, task(Some("peer"), "there"));
        open(&peer, &local, task(None, "here"));
        open(&local, &peer, task(Some("peer"), "there"));
        let state = |cx: &mut gpui::VisualTestContext| {
            peer.update(cx, |chat, cx| {
                (
                    chat.application_vim.region,
                    chat.sidebar.read(cx).vim_selected().cloned(),
                )
            })
        };
        let opened = state(cx);
        // The keys reach the Chat now on screen: k leaves the open task.
        cx.simulate_keystrokes("k");
        let moved = state(cx);
        assert_eq!(
            opened,
            (
                ChatRegion::Sidebar,
                Some(SidebarTarget::Task("there".into()))
            ),
            "after k: {moved:?}"
        );
        assert_ne!(moved.1, opened.1, "k reaches the swapped-in Chat");
    }

    /// What menu, if any, the chat and its sidebar show.
    fn open_menu(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) -> String {
        chat.update(cx, |this, cx| {
            let sidebar = this.sidebar.read(cx);
            let mut open = Vec::new();
            if let Some(popup) = this.popup.open_key() {
                open.push(format!("{popup:?}"));
            }
            if sidebar.header_menu_open() {
                open.push("View".to_string());
            }
            if let Some(task) = sidebar.task_menu() {
                open.push(format!("Task({task})"));
            }
            if let Some(root) = sidebar.project_menu() {
                open.push(format!("ProjectMenu({root})"));
            }
            open.join(" + ")
        })
    }

    /// Press the middle of the element with `selector`. The sidebar is a
    /// cached view, so refresh first: a reused view keeps its listeners but
    /// not its debug bounds. After a refresh the next paint has to put
    /// those bounds back; one extra frame covers a park that finished
    /// before that paint.
    fn press(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let bounds = (0..2)
            .find_map(|_| {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                cx.debug_bounds(selector)
            })
            .unwrap_or_else(|| panic!("{selector} is not on screen"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    }

    #[gpui::test]
    fn scratch_menu_preserves_draft_and_returns_keyboard_focus(cx: &mut TestAppContext) {
        for application_vim in [false, true] {
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.set_application_vim_enabled(false, cx);
                this.new_session(cx);
                this.set_application_vim_enabled(application_vim, cx);
                this.composer_vim_enabled = false;
                this.selected_model = Some("chosen-model".into());
                this.composer.as_ref().unwrap().update(cx, |input, cx| {
                    input.set_vim_enabled(false, cx);
                    input.set_text("My unsent draft", cx);
                });
                this.draft_attachments
                    .push(attachments::DraftAttachment::preparing(
                        1,
                        "notes.txt".into(),
                    ));
            });
            press(cx, "root-picker");
            cx.simulate_keystrokes(if application_vim {
                "j enter"
            } else {
                "down enter"
            });
            cx.run_until_parked();
            cx.update(|window, app| {
                let this = chat.read(app);
                assert!(this.scratch_project);
                assert!(!this.popup.is_open(&ChatPopup::Project));
                assert!(!this.session_setup_pending);
                let composer = this.composer.as_ref().unwrap().read(app);
                assert_eq!(composer.text(), "My unsent draft");
                let expected_focus = if application_vim {
                    // Project selection follows the same navigation-mode
                    // focus handoff as the existing folder picker.
                    this.application_focus.clone()
                } else {
                    Some(composer.focus_handle(app))
                };
                assert_eq!(window.focused(app), expected_focus);
                assert_eq!(this.draft_attachments.len(), 1);
                assert_eq!(this.selected_model.as_deref(), Some("chosen-model"));
            });
            if application_vim {
                // Use the shipped region command, not a direct focus call:
                // the closed popup must relinquish its keyboard context.
                cx.simulate_keystrokes("ctrl-w l");
            }
            cx.update(|window, app| {
                let this = chat.read(app);
                assert_eq!(
                    window.focused(app),
                    Some(this.composer.as_ref().unwrap().focus_handle(app))
                );
            });
            cx.simulate_keystrokes("end space j k l");
            cx.update(|_, app| {
                assert_eq!(
                    chat.read(app).composer.as_ref().unwrap().read(app).text(),
                    "My unsent draft jkl"
                );
            });
        }
    }

    #[gpui::test]
    fn feedback_form_accepts_normal_typing_with_application_vim(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.set_application_vim_enabled(true, cx);
            this.composer.as_ref().unwrap().update(cx, |input, cx| {
                input.set_vim_enabled(true, cx);
                input.set_text("Unsent chat draft", cx);
            });
        });
        press(cx, "open-settings");
        press(cx, "send-feedback");
        let input = chat.update(cx, |this, _| this.feedback.as_ref().unwrap().input.clone());
        let composer = chat.update(cx, |this, _| this.composer.clone().unwrap());
        cx.simulate_keystrokes("i j k l o g g i n g");
        assert_eq!(input.update(cx, |input, _| input.text()), "ijklogging");
        assert_eq!(input.update(cx, |input, _| input.vim_mode()), None);
        cx.simulate_keystrokes("left backspace right shift-enter");
        cx.simulate_input("Second line");
        assert_eq!(
            input.update(cx, |input, _| input.text()),
            "ijkloggig\nSecond line"
        );
        for enabled in [false, true] {
            chat.update(cx, |this, cx| this.set_application_vim_enabled(enabled, cx));
            cx.run_until_parked();
            cx.simulate_keystrokes("x");
        }
        assert_eq!(
            input.update(cx, |input, _| input.text()),
            "ijkloggig\nSecond linexx"
        );
        let focus = cx.update(|window, app| window.focused(app));
        cx.simulate_keystrokes("tab tab tab tab tab tab");
        assert_eq!(cx.update(|window, app| window.focused(app)), focus);
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "Unsent chat draft"
        );
        cx.simulate_keystrokes("escape");
        assert!(chat.update(cx, |this, _| this.feedback.is_none()));
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "Unsent chat draft"
        );
    }

    #[gpui::test]
    fn feedback_form_keeps_typing_out_of_chat_and_rejects_empty_submission(
        cx: &mut TestAppContext,
    ) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        let composer = chat.update(cx, |this, _| this.composer.clone().expect("composer"));
        composer.update(cx, |input, cx| input.set_text("Unsent chat draft", cx));
        press(cx, "open-settings");
        press(cx, "send-feedback");
        press(cx, "feedback-submit");
        assert!(chat.update(cx, |this, _| this.feedback.is_some()));
        cx.run_until_parked();
        let input_focus = cx.update(|window, app| window.focused(app));
        cx.simulate_keystrokes("tab tab tab tab tab tab");
        assert_eq!(cx.update(|window, app| window.focused(app)), input_focus);
        cx.simulate_input("Feedback draft, not a chat message");
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "Unsent chat draft"
        );
        cx.simulate_keystrokes("escape");
        assert!(chat.update(cx, |this, _| this.feedback.is_none()));
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "Unsent chat draft"
        );
    }

    #[gpui::test]
    fn unsaved_local_work_has_a_retry_beside_both_chat_composers(cx: &mut TestAppContext) {
        use crate::ui::store_gate::RetryStorePersistence;
        use maple_agent::store::{PersistenceFailure, PersistenceFailureReason};
        use std::cell::Cell;
        use std::rc::Rc;

        let (chat, cx) = chat_window(cx, |this, _| {
            this.persistence_status.failure = Some(PersistenceFailure {
                store_id: Some("local-store".into()),
                revision: 1,
                reason: PersistenceFailureReason::DiskFull,
            });
        });
        let retries = Rc::new(Cell::new(0));
        let observed = retries.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&chat, move |_, _: &RetryStorePersistence, _| {
                observed.set(observed.get() + 1);
            })
        });
        for has_history in [false, true] {
            if has_history {
                chat.update(cx, |this, cx| {
                    this.replace_timeline(vec![user_item("saved", "Earlier message")]);
                    cx.notify();
                });
            }
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let composer = cx.debug_bounds("composer-box").expect("composer");
            let feedback = cx
                .debug_bounds("chat-persistence-feedback")
                .expect("unsaved-work feedback");
            assert!(
                feedback.top() >= composer.bottom(),
                "save feedback stays beside the composer, outside the window header"
            );
            press(cx, "retry-local-store-persistence");
            cx.run_until_parked();
        }
        assert_eq!(
            retries.get(),
            2,
            "each click requests a desktop-owned retry"
        );
        chat.update(cx, |this, cx| {
            this.persistence_status.failure = None;
            cx.notify();
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-persistence-feedback").is_none());
        assert!(cx.debug_bounds("retry-local-store-persistence").is_none());
    }

    /// The task's integrations and permission mode have one home, the strip
    /// above the box, on a new task as in a conversation, at their defaults
    /// too, and never beside the model.
    #[gpui::test]
    fn the_strip_shows_on_a_new_task(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = None;
            this.models = vec!["voxtral-small-24b".to_string()];
            this.permission_mode = AgentPermissionMode::Auto;
            this.mcp_enabled_count = 0;
        });
        for task in ["a new task", "a conversation"] {
            if task == "a conversation" {
                chat.update(cx, |this, cx| {
                    this.selected_session = Some("s1".into());
                    this.replace_timeline(vec![user_item("u1", "hi")]);
                    cx.notify();
                });
            }
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let strip = cx
                .debug_bounds("composer-strip")
                .unwrap_or_else(|| panic!("the strip on {task}"));
            let composer = cx.debug_bounds("composer-box").expect("the box");
            let chips = cx.debug_bounds("composer-chips").expect("the box's row");
            assert!(
                strip.bottom() <= composer.top(),
                "the strip is above the box on {task}"
            );
            for id in ["mcp-menu", "permission-mode-menu"] {
                let control = cx
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("{id} on {task}"));
                assert!(
                    strip.contains(&control.center()),
                    "{id} sits in the strip on {task}"
                );
                assert!(
                    !chips.contains(&control.center()),
                    "{id} is not beside the model on {task}"
                );
            }
        }
    }

    /// `+` attaches and only attaches, on a new task and in a conversation:
    /// it opens the attach popover, which offers neither the permission
    /// mode nor the integrations. Both live in the strip.
    #[gpui::test]
    fn plus_only_attaches(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let backend = backend_with_mcp_servers(cx, "plus-attaches", vec![mcp_server("docs", true)]);
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("plus-attaches"));
            this.selected_session = None;
            this.new_session(cx);
        });
        wait_until(&chat, cx, "the draft's rows loading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        for task in ["a new task", "a conversation"] {
            if task == "a conversation" {
                chat.update(cx, |this, cx| {
                    this.selected_session = Some("s1".into());
                    this.replace_timeline(vec![user_item("u1", "hi")]);
                    cx.notify();
                });
            }
            press(cx, "composer-add");
            assert_eq!(open_menu(&chat, cx), "Attach", "+ on {task}");
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("attach-well").is_some(),
                "+ attaches on {task}"
            );
            for id in [
                "mode-control",
                "mode-auto",
                "mcp-Mcp-docs",
                "mcp-manage",
                "integrations-menu",
                "mode-menu",
            ] {
                assert!(cx.debug_bounds(id).is_none(), "+ on {task} offers {id}");
            }
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
    }

    /// The placeholder follows the task: a new task asks for work, a task
    /// between turns takes a reply, and a running one queues a follow-up.
    /// A side question keeps its own.
    #[gpui::test]
    fn the_placeholder_follows_the_task(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = None;
        });
        let placeholder = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            chat.read_with(cx, |this, _| this.composer_placeholder)
        };
        assert_eq!(placeholder(&chat, cx), COMPOSER_PLACEHOLDER);
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.replace_timeline(vec![user_item("u1", "hi")]);
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), REPLY_PLACEHOLDER);
        chat.update(cx, |this, cx| {
            this.active_runs.insert("s1".into(), "r1".into());
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), QUEUE_PLACEHOLDER);
        chat.update(cx, |this, cx| {
            this.steer_active_run_messages = true;
            cx.notify();
        });
        assert_eq!(
            placeholder(&chat, cx),
            REPLY_PLACEHOLDER,
            "a message steers into the run, so it is a reply"
        );
        // A first send's task is being created, which counts as running: the
        // box asks for a reply when messages steer, else for a follow-up.
        chat.update(cx, |this, cx| {
            this.active_runs.clear();
            this.selected_session = None;
            this.session_setup_pending = true;
            cx.notify();
        });
        assert_eq!(
            placeholder(&chat, cx),
            REPLY_PLACEHOLDER,
            "a message steers there too, so the box never asks to queue first"
        );
        chat.update(cx, |this, cx| {
            this.steer_active_run_messages = false;
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), QUEUE_PLACEHOLDER);
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.session_setup_pending = false;
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), REPLY_PLACEHOLDER);
        // A message on its way into the open task counts as running too;
        // when messages steer, the box still asks for a reply.
        chat.update(cx, |this, cx| {
            this.steer_active_run_messages = true;
            this.sending_previews.insert(
                "send-1".into(),
                sending::SendPreview::new(Some("s1".into()), "hello", &[]),
            );
            cx.notify();
        });
        assert!(chat.read_with(cx, |this, _| this.send_pending()));
        assert_eq!(
            placeholder(&chat, cx),
            REPLY_PLACEHOLDER,
            "a message being admitted steers, so it is a reply"
        );
        chat.update(cx, |this, cx| {
            this.steer_active_run_messages = false;
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), QUEUE_PLACEHOLDER);
        chat.update(cx, |this, cx| {
            this.sending_previews.clear();
            cx.notify();
        });
        assert_eq!(placeholder(&chat, cx), REPLY_PLACEHOLDER);
        let key = chat.read_with(cx, |this, cx| {
            this.composer.clone().unwrap().read(cx).placeholder_key()
        });
        assert_eq!(key, Some(REPLY_PLACEHOLDER), "the field shows it");
    }

    /// The round button does one job at a time: dictate an empty draft,
    /// send a written one, stop a run, and queue a draft written during
    /// one, with the mic beside it whenever it is not the mic itself.
    #[gpui::test]
    fn the_round_button_follows_the_draft_and_the_run(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.audio_caps.transcription = true;
        });
        let looks = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            ["record-voice", "send-message", "stop-run"]
                .into_iter()
                .filter(|id| cx.debug_bounds(id).is_some())
                .collect::<Vec<_>>()
        };
        let write = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext, text: &str| {
            chat.update(cx, |this, cx| {
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.set_text(text, cx));
            });
        };
        assert_eq!(looks(cx), ["record-voice"], "an empty draft dictates");
        assert!(cx.debug_bounds("record-voice-aside").is_some());
        write(&chat, cx, "hello");
        assert_eq!(looks(cx), ["send-message"], "a draft sends");
        let aside = cx
            .debug_bounds("record-voice-aside")
            .expect("the mic aside");
        assert!(
            aside.size.width > px(20.),
            "the mic waits beside Send: {aside:?}"
        );
        write(&chat, cx, "");
        chat.update(cx, |this, cx| {
            this.active_runs.insert("s1".into(), "r1".into());
            cx.notify();
        });
        assert_eq!(looks(cx), ["stop-run"], "a run stops");
        let aside = cx
            .debug_bounds("record-voice-aside")
            .expect("the mic aside");
        assert!(
            aside.size.width > px(20.),
            "the mic waits beside Stop, for a follow-up: {aside:?}"
        );
        write(&chat, cx, "next");
        assert_eq!(looks(cx), ["send-message"], "a draft during a run queues");
        let queue = cx.debug_bounds("send-message").unwrap();
        assert!(
            queue.size.width > px(48.),
            "it widens to say Queue: {queue:?}"
        );
        use crate::ui::chat::composer::PrimaryAction;
        let primary = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.read_with(cx, |this, _| {
                this.primary_action(true, false, false, true, true)
            })
        };
        write(&chat, cx, "/btw why?");
        cx.run_until_parked();
        assert_eq!(
            primary(&chat, cx),
            PrimaryAction::Send,
            "a side question is asked at once"
        );
        chat.update(cx, |this, cx| {
            this.btw = Some(SideQuestionPanel {
                request_id: "btw-1".to_string(),
                turns: Vec::new(),
                revision: 0,
                pending: false,
                error: None,
            });
            cx.notify();
        });
        write(&chat, cx, "and then?");
        cx.run_until_parked();
        assert_eq!(
            primary(&chat, cx),
            PrimaryAction::Send,
            "so is a plain message while the side thread is open"
        );
        // A path is not a side question: the send path queues it behind
        // the run, and the button says so.
        write(&chat, cx, "/tmp/example");
        cx.run_until_parked();
        assert_eq!(
            primary(&chat, cx),
            PrimaryAction::Queue,
            "a path queues with the side thread open"
        );
        chat.update(cx, |this, cx| {
            this.btw = None;
            cx.notify();
        });
        write(&chat, cx, "/compact");
        cx.run_until_parked();
        assert_eq!(
            primary(&chat, cx),
            PrimaryAction::Send,
            "a command runs at once too"
        );
        // Only the built-ins: anything else that starts with "/" is a
        // message to the model, and waits for the run like one.
        chat.update(cx, |this, _| {
            this.slash_commands = vec![maple_agent::agent::AgentSlashCommand {
                name: "deploy".to_string(),
                description: "Deploy the app".to_string(),
                input_hint: None,
            }];
        });
        for (draft, why) in [
            ("/deploy staging", "a skill queues"),
            ("/nope", "so does an unknown command"),
            ("/Users/me/notes.md", "and a path"),
        ] {
            write(&chat, cx, draft);
            cx.run_until_parked();
            assert_eq!(primary(&chat, cx), PrimaryAction::Queue, "{why}");
        }
        write(&chat, cx, "after that");
        cx.run_until_parked();
        assert_eq!(primary(&chat, cx), PrimaryAction::Queue);
        // When new messages steer by default, the same draft goes into the
        // run, and the button says so.
        chat.update(cx, |this, _| this.steer_active_run_messages = true);
        assert_eq!(
            primary(&chat, cx),
            PrimaryAction::Steer,
            "a draft steers when that is the default"
        );
    }

    /// Shows each mode in an open permissions menu, from Full access, whose
    /// short note is one line, to Read only: every mode's note must be as
    /// tall as that one line, and the menu must keep one width throughout.
    /// It sets the mode itself, as the keys that step it have their own
    /// tests. On a task a step also goes to the backend, which refuses the
    /// fixture's task on its own thread at a time that varies by machine.
    fn assert_mode_notes_fit(
        chat: &gpui::Entity<ChatScreen>,
        cx: &mut gpui::VisualTestContext,
        menu: &'static str,
    ) {
        let mut seen = Vec::new();
        for mode in [
            AgentPermissionMode::FullAccess,
            AgentPermissionMode::Auto,
            AgentPermissionMode::ReadOnly,
        ] {
            chat.update(cx, |this, cx| {
                this.permission_mode = mode;
                cx.notify();
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            let note = cx.debug_bounds("mode-note").expect("the mode's note");
            let panel = cx
                .debug_bounds(menu)
                .unwrap_or_else(|| panic!("{menu} open"));
            seen.push((mode, note.size.height, panel.size.width));
        }
        let (_, line, width) = seen[0];
        for (mode, height, panel_width) in &seen {
            assert_eq!(
                *height, line,
                "{mode:?}'s note on one line in {menu}: {seen:?}"
            );
            assert_eq!(
                *panel_width, width,
                "{mode:?} keeps {menu}'s width: {seen:?}"
            );
        }
    }

    /// Each permission mode's note sits on one line in the strip's
    /// popover on a new task, and picking a mode never resizes it. At the
    /// old fixed width, longer notes, such as German's and Spanish's,
    /// wrapped and could leave a word alone on the second line.
    #[gpui::test]
    fn each_permission_note_sits_on_one_line(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let backend = backend_with_mcp_servers(cx, "mode-notes", vec![mcp_server("docs", false)]);
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("mode-notes"));
            this.selected_session = None;
            this.new_session(cx);
        });
        wait_until(&chat, cx, "the draft's rows loading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        press(cx, "permission-mode-menu");
        assert_eq!(open_menu(&chat, cx), "Mode");
        assert_mode_notes_fit(&chat, cx, "mode-menu");
    }

    /// The strip's Permissions popover holds the same switch, and its
    /// notes sit on one line too.
    #[gpui::test]
    fn the_strip_permission_notes_sit_on_one_line(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        cx.run_until_parked();
        press(cx, "permission-mode-menu");
        assert_mode_notes_fit(&chat, cx, "mode-menu");
    }

    /// The control is the strip popover's one row: Left and Right step the
    /// mode from anywhere in it and land the keyboard there, and Enter
    /// closes it with the mode as it is. Each key is checked as it lands,
    /// before the executor runs: the fixture's task is only on screen, so
    /// the backend refuses the step on its own thread, at a time that
    /// varies by machine, and the refusal puts the chip back.
    #[gpui::test]
    fn the_strip_permissions_step_on_their_row(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.permission_mode = AgentPermissionMode::Auto;
        });
        cx.run_until_parked();
        press(cx, "permission-mode-menu");
        let window = cx.update(|window, _| window.window_handle());
        for (key, mode) in [
            ("right", AgentPermissionMode::FullAccess),
            ("left", AgentPermissionMode::Auto),
            ("left", AgentPermissionMode::ReadOnly),
        ] {
            cx.dispatch_keystroke(window, gpui::Keystroke::parse(key).unwrap());
            chat.read_with(cx, |this, _| {
                assert_eq!(this.permission_mode, mode, "{key} steps to {mode:?}");
                assert_eq!(
                    this.popup.highlighted().cloned(),
                    Some("mode-control".into()),
                    "the keyboard is on the control"
                );
            });
        }
        cx.dispatch_keystroke(window, gpui::Keystroke::parse("enter").unwrap());
        chat.read_with(cx, |this, _| {
            assert!(this.popup.open_key().is_none(), "Enter closes it");
            assert_eq!(
                this.permission_mode,
                AgentPermissionMode::ReadOnly,
                "with the mode as it is"
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("mode-menu").is_none(), "and its panel goes");
    }

    /// A note too long for a narrow window wraps without leaving its last
    /// word alone on a line: its last two words wrap together.
    #[gpui::test]
    fn a_wrapping_note_keeps_its_last_two_words_together(cx: &mut TestAppContext) {
        let cx = cx.add_empty_window();
        cx.update(|window, _| {
            let font_size = gpui::px(12.);
            let shape = |text: &gpui::SharedString, wrap: Option<gpui::Pixels>| {
                let run = gpui::TextRun {
                    len: text.len(),
                    font: gpui::font(crate::assets::FONT_BODY),
                    color: gpui::black(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_text(text.clone(), font_size, &[run], wrap, None)
                    .expect("shaped")
            };
            // The text of the last line, wrapped at `wrap`.
            let last_line = |text: &gpui::SharedString, wrap: gpui::Pixels| {
                let lines = shape(text, Some(wrap));
                let line = &lines[0];
                let start = line.wrap_boundaries.last().map_or(0, |boundary| {
                    line.unwrapped_layout.runs[boundary.run_ix].glyphs[boundary.glyph_ix].index
                });
                line.text[start..].trim().to_string()
            };
            let plain =
                gpui::SharedString::from("Reads and builds run. Maple asks before anything else.");
            let held = crate::ui::typography::keep_last_words_together(&plain);
            // A pixel too narrow for the whole note, as the wrapper measures it.
            let narrow = crate::ui::typography::single_line_width(
                window,
                &plain,
                crate::assets::FONT_BODY,
                font_size,
            ) - gpui::px(1.);
            assert_eq!(
                last_line(&plain, narrow),
                "else.",
                "the orphan this prevents"
            );
            assert_eq!(last_line(&held, narrow), "anything\u{a0}else.");
        });
    }

    /// A new task sets its integrations and permission mode from the strip,
    /// as a conversation does: the integrations list their rows and switch
    /// them, and the arrow keys step the mode in its popover.
    #[gpui::test]
    fn a_new_tasks_strip_sets_its_integrations_and_mode(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.update(|cx| cx.set_reduce_motion(true));
        let backend = backend_with_mcp_servers(cx, "new-strip", vec![mcp_server("docs", false)]);
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("new-strip"));
            this.selected_session = None;
            this.new_session(cx);
        });
        wait_until(&chat, cx, "the draft's rows loading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        chat.update(cx, |this, cx| {
            this.permission_mode = AgentPermissionMode::Auto;
            cx.notify();
        });
        press(cx, "mcp-menu");
        assert_eq!(open_menu(&chat, cx), "Integrations");
        wait_until(&chat, cx, "the rows reloading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("mcp-Mcp-docs").is_some(), "its rows");
        assert!(
            cx.debug_bounds("mcp-manage").is_some(),
            "Manage stays under the list"
        );
        press(cx, "mcp-Mcp-docs");
        assert_eq!(chat.read_with(cx, |this, _| this.mcp_enabled_count), 1);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        press(cx, "permission-mode-menu");
        assert_eq!(open_menu(&chat, cx), "Mode");
        let mode = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.read_with(cx, |this, _| this.permission_mode)
        };
        cx.simulate_keystrokes("right");
        assert_eq!(mode(&chat, cx), AgentPermissionMode::FullAccess);
        cx.simulate_keystrokes("left left");
        assert_eq!(mode(&chat, cx), AgentPermissionMode::ReadOnly);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            this.set_permission_mode(AgentPermissionMode::Auto, cx)
        });
    }

    /// A press on the strip's mode control that is released beside it, on
    /// the popover's row, changes nothing and leaves the popover open.
    #[gpui::test]
    fn a_press_released_off_the_mode_control_changes_nothing(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.update(|cx| cx.set_reduce_motion(true));
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            this.permission_mode = AgentPermissionMode::Auto;
            cx.notify();
        });
        press(cx, "permission-mode-menu");
        assert_eq!(open_menu(&chat, cx), "Mode");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let row = cx.debug_bounds("mode-control").expect("the mode row");
        let segment = cx.debug_bounds("mode-readOnly").expect("a mode");
        cx.simulate_mouse_down(
            segment.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.simulate_mouse_up(
            gpui::point(row.left() + px(2.), segment.center().y),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert_eq!(open_menu(&chat, cx), "Mode", "the row took no click");
        assert_eq!(
            chat.read_with(cx, |this, _| this.permission_mode),
            AgentPermissionMode::Auto
        );
    }

    /// A long integrations list in the strip's menu scrolls its rows and
    /// keeps Manage in view under them, inside the menu.
    #[gpui::test]
    fn a_long_integrations_list_keeps_manage_in_view(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let servers = (0..24)
            .map(|index| mcp_server(&format!("server-{index:02}"), false))
            .collect();
        let backend = backend_with_mcp_servers(cx, "long-integrations", servers);
        let (chat, cx) = chat_window_in(cx, backend, |this, cx| {
            this.project_root = Some(mcp_project("long-integrations"));
            this.selected_session = None;
            this.new_session(cx);
        });
        wait_until(&chat, cx, "the draft's rows loading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        press(cx, "mcp-menu");
        wait_until(&chat, cx, "the rows reloading", |this| {
            this.draft_mcp_defaults.is_some()
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let menu = cx
            .debug_bounds("integrations-menu")
            .expect("the integrations menu");
        let manage = cx.debug_bounds("mcp-manage").expect("Manage");
        assert!(
            menu.top() <= manage.top() && manage.bottom() <= menu.bottom(),
            "Manage stays inside the menu: {menu:?} {manage:?}"
        );
        assert!(
            menu.size.height <= px(440.),
            "the menu keeps its cap: {menu:?}"
        );
        assert!(cx.debug_bounds("mcp-Mcp-server-00").is_some());
    }

    /// The strip's controls are tab stops: Space or Enter on one opens its
    /// menu, as a press does, without typing into the draft.
    #[gpui::test]
    fn the_strip_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        composer.update(cx, |input, cx| input.set_text("Unsent draft", cx));
        cx.run_until_parked();
        for (control, menu) in [
            ("mcp-menu", "Integrations"),
            ("permission-mode-menu", "Mode"),
        ] {
            // A press focuses the control; closing its menu hands focus back.
            press(cx, control);
            assert_eq!(open_menu(&chat, cx), menu);
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            let trigger = cx
                .update(|window, app| window.focused(app))
                .expect("focus returns to the control");
            assert!(trigger.tab_stop, "{control} is a tab stop");
            for key in ["space", "enter"] {
                cx.simulate_keystrokes(key);
                cx.update(|window, app| {
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                            keystroke: gpui::Keystroke::parse(key).unwrap(),
                        }),
                        app,
                    );
                });
                cx.run_until_parked();
                assert_eq!(open_menu(&chat, cx), menu, "{key} on {control}");
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            }
            assert_eq!(
                composer.update(cx, |input, _| input.text()),
                "Unsent draft",
                "{control} keeps its keys from the draft"
            );
        }
    }

    /// The attach popover names the paste key and holds the keyboard while
    /// it is open: the key attaches the image on the clipboard from there,
    /// as it does in the message field, and closes the popover.
    #[gpui::test]
    fn the_attach_popover_pastes_an_image(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        press(cx, "composer-add");
        assert_eq!(open_menu(&chat, cx), "Attach");
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes());
        cx.write_to_clipboard(gpui::ClipboardItem::new_image(&image));
        cx.simulate_keystrokes("secondary-v");
        cx.run_until_parked();
        chat.read_with(cx, |this, _| {
            assert_eq!(this.draft_attachments.len(), 1, "the image is attached");
            assert!(this.popup.open_key().is_none(), "and the popover closes");
        });
    }

    /// The round button is a tab stop while it dictates, as the strip's
    /// controls are: Tab from the field reaches it and Space presses it,
    /// here to stop listening. (Starting would open the real microphone.)
    #[gpui::test]
    fn the_round_mic_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.audio_caps.transcription = true;
            this.recording = true;
            this.recording_since = Some(motion::now());
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let mic = cx
            .debug_bounds("record-voice")
            .expect("the round button listens");
        // A press focuses it; released off it, it does not stop.
        cx.simulate_mouse_down(
            mic.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.simulate_mouse_up(
            gpui::point(mic.left() - px(80.), mic.center().y),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert!(
            chat.read_with(cx, |this, _| this.recording),
            "still listening"
        );
        let button = cx
            .update(|window, app| window.focused(app))
            .expect("the press focuses the button");
        assert!(button.tab_stop, "the round button is a tab stop");
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let field = cx.update(|_, app| composer.read(app).focus_handle(app));
        cx.update(|window, app| window.focus(&field, app));
        let mut reached = false;
        for _ in 0..12 {
            cx.simulate_keystrokes("tab");
            if cx.update(|window, app| window.focused(app)).as_ref() == Some(&button) {
                reached = true;
                break;
            }
        }
        assert!(reached, "Tab from the field reaches it");
        cx.simulate_keystrokes("space");
        cx.update(|window, app| {
            window.dispatch_event(
                gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                    keystroke: gpui::Keystroke::parse("space").unwrap(),
                }),
                app,
            );
        });
        chat.read_with(cx, |this, _| {
            assert!(!this.recording, "Space stops listening");
        });
        assert_eq!(
            composer.update(cx, |input, _| input.text()),
            "",
            "and types nothing"
        );
    }

    /// A reconnect's snapshot does not say which runs compact, and a
    /// compaction may have ended while the window was away: its task does
    /// not go on saying it compacts.
    #[gpui::test]
    fn a_reconnect_forgets_compactions_it_cannot_confirm(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentRunEvent;
        let (chat, cx) = chat_window(cx, |_, _| {});
        chat.update(cx, |this, cx| {
            let task = summary("s1", "Task");
            this.sessions = vec![task.clone()];
            this.active_runs.insert("s1".into(), "r1".into());
            this.apply_service_event(
                AgentServiceEvent::Run {
                    session_id: "s1".into(),
                    run_id: "r1".into(),
                    event: AgentRunEvent::Compacting,
                },
                cx,
            );
            assert!(this.compacting());
            // The same run is still going after the drop.
            this.apply_recovery_snapshot(
                crate::backend::RecoverySnapshot {
                    bootstrap: crate::backend::LocalBootstrap {
                        project_root: None,
                        recent_roots: Vec::new(),
                        latest: None,
                        sessions: Vec::new(),
                        questions: Vec::new(),
                    },
                    status: maple_agent::agent::AgentRuntimeStatus {
                        running: true,
                        project_root: None,
                        model: None,
                        active_runs: [("s1".to_string(), "r1".to_string())].into(),
                    },
                    selected: Some(maple_agent::agent::AgentSessionDetail {
                        timeline_revision: 1,
                        session: task,
                        timeline: Vec::new(),
                        mcp_errors: Vec::new(),
                        queue: maple_agent::agent::AgentDesktopQueueSnapshot {
                            revision: 1,
                            items: Vec::new(),
                        },
                    }),
                },
                this.selection_generation,
                cx,
            );
            assert!(!this.compacting(), "no compaction it cannot confirm");
        });
    }

    /// In a narrow window the strip's controls keep to their own room: the
    /// integrations and the mode never run under a compaction's status, and
    /// nothing leaves the strip. The integrations give up their word first,
    /// then the mode its name; the words come back with the room, and new
    /// words are measured again.
    #[gpui::test]
    fn the_strip_fits_a_narrow_window(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.permission_mode = AgentPermissionMode::FullAccess;
            this.set_session_mcp(vec![
                draft_mcp_row(mcp_server("docs", true)),
                draft_mcp_row(mcp_server("search", true)),
            ]);
            // A compaction's status takes the strip's other side.
            this.compaction_requested.insert("s1".into());
        });
        // The integrations' and the mode's widths, once the strip settles on
        // the frames it asks for itself.
        let settle = |cx: &mut gpui::VisualTestContext, at: &str| {
            cx.run_until_parked();
            for _ in 0..4 {
                cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
            }
            let strip = cx.debug_bounds("composer-strip").expect("the strip");
            let bounds: Vec<_> = ["mcp-menu", "permission-mode-menu", "composer-compacting"]
                .into_iter()
                .map(|id| {
                    let bounds = cx.debug_bounds(id).unwrap_or_else(|| panic!("{id} {at}"));
                    (id, bounds)
                })
                .collect();
            for (index, (id, control)) in bounds.iter().enumerate() {
                assert!(
                    control.left() >= strip.left() && control.right() <= strip.right(),
                    "{id} leaves the strip {at}: {control:?} {strip:?}"
                );
                for (other_id, other) in &bounds[index + 1..] {
                    assert!(
                        !control.intersects(other),
                        "{id} overlaps {other_id} {at}: {control:?} {other:?}"
                    );
                }
            }
            (bounds[0].1.size.width, bounds[1].1.size.width)
        };
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        let wide = settle(cx, "at 1280px");
        // Narrower and narrower, until the mode too has given up its name.
        let mut widths = Vec::new();
        let mut width = 1240.;
        while width >= 360. {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            let fit = settle(cx, &format!("at {width}px"));
            widths.push((width, fit));
            if fit.1 < wide.1 {
                break;
            }
            width -= 40.;
        }
        let integrations = widths
            .iter()
            .position(|(_, fit)| fit.0 < wide.0)
            .unwrap_or_else(|| panic!("the integrations keep their word: {widths:?}"));
        let mode = widths
            .iter()
            .position(|(_, fit)| fit.1 < wide.1)
            .unwrap_or_else(|| panic!("the mode keeps its name: {widths:?}"));
        assert!(
            integrations < mode,
            "the integrations drop their word first: {widths:?}"
        );
        let narrowest = widths[mode].0;
        cx.simulate_resize(gpui::size(px(1280.), px(800.)));
        assert_eq!(
            settle(cx, "at 1280px again"),
            wide,
            "the words come back with the room"
        );

        // New words in a narrow strip are measured afresh.
        cx.simulate_resize(gpui::size(px(narrowest), px(800.)));
        settle(cx, &format!("at {narrowest}px"));
        for mode in [
            AgentPermissionMode::ReadOnly,
            AgentPermissionMode::FullAccess,
        ] {
            chat.update(cx, |this, cx| {
                this.permission_mode = mode;
                cx.notify();
            });
            settle(cx, &format!("in {mode:?} at {narrowest}px"));
        }
    }

    /// The strip says nothing about the context window: its status side
    /// stays empty while no compaction runs, and holds only a quiet status
    /// while one does.
    #[gpui::test]
    fn the_strip_shows_context_only_while_compacting(cx: &mut TestAppContext) {
        use maple_agent::agent::AgentRunEvent;
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.active_runs.insert("s1".into(), "r1".into());
        });
        let status = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            cx.debug_bounds("composer-strip-status")
                .expect("the strip's status side")
        };
        let deliver =
            |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext, event: AgentRunEvent| {
                chat.update(cx, |this, cx| {
                    this.handle_run_event("s1", "r1", event, cx);
                    cx.notify();
                });
            };
        assert_eq!(
            status(cx).size.width,
            px(0.),
            "nothing while no compaction runs"
        );
        assert!(cx.debug_bounds("composer-compacting").is_none());
        deliver(&chat, cx, AgentRunEvent::Compacting);
        let side = status(cx);
        let compacting = cx
            .debug_bounds("composer-compacting")
            .expect("the compaction's status");
        assert!(
            side.contains(&compacting.center()),
            "{side:?} {compacting:?}"
        );
        deliver(&chat, cx, AgentRunEvent::Compacted);
        assert_eq!(status(cx).size.width, px(0.), "and nothing once it ends");
    }

    /// Compact goes only for the task it shows: not while another task is
    /// highlighted and still loading, while the composer still describes
    /// the last one, nor while the task's mode change is on its way, nor
    /// while it compacts. `/compact` asks the host for nothing then.
    #[gpui::test]
    fn compact_waits_for_the_task_it_shows(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        let asked = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.read_with(cx, |this, _| !this.compaction_requested.is_empty())
        };
        for waits in ["another task loading", "a mode change"] {
            chat.update(cx, |this, cx| {
                match waits {
                    "another task loading" => this.loading_session = Some("s2".into()),
                    _ => {
                        this.loading_session = None;
                        this.mode_saves.insert(
                            "s1".into(),
                            ModeSave {
                                before: AgentPermissionMode::Auto,
                                sent: AgentPermissionMode::ReadOnly,
                                next: None,
                                epoch: this.host_recovery.epoch,
                                revision: None,
                                reported: false,
                                since: motion::now(),
                            },
                        );
                    }
                }
                cx.notify();
            });
            chat.update(cx, |this, cx| {
                this.compact_now(cx);
                this.send_text("/compact".into(), cx);
            });
            assert!(!asked(&chat, cx), "/compact waits for {waits}");
        }
        chat.update(cx, |this, cx| {
            this.mode_saves.clear();
            this.compact_now(cx);
        });
        assert!(asked(&chat, cx), "then it goes");
    }

    /// The strip changes only the task it shows. While another task is
    /// highlighted and still loading, the strip still describes the last
    /// one, so its mode and integration switches change nothing, rather
    /// than the task being left.
    #[gpui::test]
    fn the_strip_waits_for_the_task_it_shows(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        let (mode, next) = chat.update(cx, |this, cx| {
            this.set_session_mcp(vec![external_agent_row("helper", false, true)]);
            this.loading_session = Some("s2".into());
            let mode = this.permission_mode;
            let next = if mode == AgentPermissionMode::FullAccess {
                AgentPermissionMode::ReadOnly
            } else {
                AgentPermissionMode::FullAccess
            };
            this.set_permission_mode(next, cx);
            this.toggle_session_mcp(
                "helper".into(),
                AgentSessionIntegrationKind::ExternalAgent,
                true,
                cx,
            );
            (mode, next)
        });
        cx.run_until_parked();
        chat.read_with(cx, |this, _| {
            assert_eq!(this.permission_mode, mode, "the mode stays");
            assert!(this.mode_saves.is_empty(), "no mode goes to the task left");
            let shown: Vec<_> = this
                .session_mcp
                .iter()
                .map(|row| (row.name.as_str(), row.enabled))
                .collect();
            assert_eq!(shown, [("helper", false)], "the switch stays");
            assert!(this.notice.is_none(), "no switch goes to the task left");
        });
        // Once the task shown has loaded, the strip changes it.
        chat.update(cx, |this, cx| {
            this.loading_session = None;
            this.set_permission_mode(next, cx);
            assert_eq!(this.permission_mode, next);
            assert!(this.mode_saves.contains_key("s1"));
        });
    }

    /// A new task's integrations that could not be listed while its first
    /// send waited for them give the text back, and the strip then says
    /// they could not be listed rather than that they are still loading.
    #[gpui::test]
    fn a_failed_integrations_read_says_so_after_a_first_send(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        chat.update(cx, |this, cx| {
            // The draft's read is still on its way, and the first send
            // waits for it.
            this.draft_mcp_generation += 1;
            this.draft_mcp_defaults = None;
            this.draft_mcp_failed = false;
            this.first_send_waiting_for_mcp = true;
            assert_eq!(
                this.integrations_unknown_text(),
                Some("chat-integrations-loading")
            );
            this.draft_mcp_read_failed("boom".into(), cx);
            assert_eq!(
                this.integrations_unknown_text(),
                Some("chat-integrations-unavailable")
            );
            assert!(!this.first_send_waiting_for_mcp, "the first send ends");
            assert!(this.notice.is_some(), "and says why");
        });
    }

    /// An integration that is on but cannot run, such as computer use
    /// without its grants, says so under its name, as the composer's list
    /// did before the strip; one that can run has no such line, so its
    /// row is shorter.
    #[gpui::test]
    fn an_integration_that_cannot_run_says_so(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        press(cx, "mcp-menu");
        chat.update(cx, |this, cx| {
            // The read the menu started is set aside for these rows.
            this.draft_mcp_generation += 1;
            this.draft_mcp_failed = false;
            this.draft_mcp_defaults = Some(Vec::new());
            this.set_session_mcp(vec![
                external_agent_row("ready", true, true),
                external_agent_row("grants", true, false),
            ]);
            cx.notify();
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let ready = cx
            .debug_bounds("mcp-ExternalAgent-ready")
            .expect("the row that can run");
        let blocked = cx
            .debug_bounds("mcp-ExternalAgent-grants")
            .expect("the row that cannot");
        assert!(
            blocked.size.height > ready.size.height,
            "the row that cannot run says so: {blocked:?} {ready:?}"
        );
    }

    /// Enter and Steer keep a draft whose dictation is still turning into
    /// text, which lands in it: sent first, the words would land in the
    /// next draft. Once the text is in, the draft sends.
    #[gpui::test]
    fn a_draft_waits_for_its_dictation(cx: &mut TestAppContext) {
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, _| {
            this.project_root = Some(root.clone());
        });
        chat.update(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "Task", &root)];
            this.selected_session = Some("s1".into());
            let composer = this.composer.clone().unwrap();
            let sent = |this: &ChatScreen| {
                this.sending_previews
                    .values()
                    .any(|send| send.session.as_deref() == Some("s1"))
            };
            composer.update(cx, |input, cx| input.set_text("Summarize", cx));
            this.transcribing = true;
            this.send_text("Summarize".into(), cx);
            this.steer_text("Summarize".into(), cx);
            assert!(!sent(this), "nothing goes while the words are on their way");
            assert_eq!(composer.read(cx).text(), "Summarize");
            // The words land, and dictation is done.
            this.transcribing = false;
            composer.update(cx, |input, cx| {
                input.set_text("Summarize the last turn", cx)
            });
            let text = composer.read(cx).text();
            assert_eq!(text, "Summarize the last turn");
            this.send_text(text, cx);
            assert!(sent(this), "the whole draft goes once they land");
        });
    }

    /// The strip asks again for a new task's integrations that could not be
    /// listed when it opens them, and until they are, the list says why it
    /// has none rather than that there are none. A list that came back
    /// empty says there are none.
    #[gpui::test]
    fn a_new_tasks_integrations_are_asked_for_again(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let root = absolute_fixture_root("work");
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.project_root = Some(root.clone());
            this.selected_session = None;
            this.new_session(cx);
        });
        // The draft's read failed.
        let failed = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.update(cx, |this, cx| {
                this.draft_mcp_generation += 1;
                this.draft_mcp_defaults = None;
                this.draft_mcp_failed = true;
                this.set_session_mcp(Vec::new());
                cx.notify();
            });
        };
        failed(&chat, cx);
        let before = chat.read_with(cx, |this, _| this.draft_mcp_generation);
        press(cx, "mcp-menu");
        assert_eq!(open_menu(&chat, cx), "Integrations");
        assert!(
            chat.read_with(cx, |this, _| this.draft_mcp_generation) > before,
            "opening them asks again"
        );
        // That read fails too.
        failed(&chat, cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("integrations-empty: chat-integrations-unavailable")
                .is_some(),
            "the list says it could not read them"
        );
        assert!(
            cx.debug_bounds("integrations-empty: chat-no-integrations")
                .is_none()
        );

        // A list that came back empty says there are none.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            this.draft_mcp_generation += 1;
            this.draft_mcp_failed = false;
            this.draft_mcp_defaults = Some(Vec::new());
            this.set_session_mcp(Vec::new());
            cx.notify();
        });
        press(cx, "mcp-menu");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("integrations-empty: chat-no-integrations")
                .is_some()
        );
    }

    /// Compact on a task too short to summarize says so plainly; any other
    /// refusal still reads as a failed compaction.
    #[test]
    fn nothing_to_compact_is_not_a_failed_compaction() {
        let nothing = compaction_refused_notice(UiFailure::from(crate::backend::HostFailure::new(
            "nothing-to-compact",
            maple_agent::agent::NOTHING_TO_COMPACT_ERROR,
        )));
        assert_eq!(
            nothing,
            crate::ui::i18n::UiText::key("chat-nothing-to-compact")
        );
        // A host from before the codes says it in English alone.
        let legacy = compaction_refused_notice(UiFailure::from(crate::backend::HostFailure::from(
            maple_agent::agent::NOTHING_TO_COMPACT_ERROR,
        )));
        assert_eq!(
            legacy,
            crate::ui::i18n::UiText::key("chat-nothing-to-compact")
        );
        // Another window's compaction runs: this one is not a failure either.
        let running = compaction_refused_notice(UiFailure::from(crate::backend::HostFailure::new(
            "already-compacting",
            maple_agent::agent::ALREADY_COMPACTING_ERROR,
        )));
        assert_eq!(
            running,
            crate::ui::i18n::UiText::key("chat-already-compacting")
        );
        let failed = compaction_refused_notice(UiFailure::from("the model refused"));
        assert!(
            matches!(
                failed,
                crate::ui::i18n::UiText::Context {
                    key: "chat-compaction-failed",
                    ..
                }
            ),
            "{failed:?}"
        );
    }

    /// Compact that fails ends, taking its status out of the strip, and
    /// says why, rather than leaving the spinner turning.
    #[gpui::test]
    fn a_failed_compaction_ends_and_says_why(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = Some("missing".into());
            this.replace_timeline(vec![user_item("u1", "hi")]);
        });
        // The fixture's host has no such task and refuses at once.
        chat.update(cx, |this, cx| this.send_text("/compact".into(), cx));
        assert!(
            chat.read_with(cx, |this, _| this.compacting()),
            "/compact starts it"
        );
        wait_until(&chat, cx, "the host's refusal", |this| !this.compacting());
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("composer-compacting").is_none());
        let notice = chat.read_with(cx, |this, _| this.notice.clone());
        assert!(
            matches!(
                notice,
                Some(crate::ui::i18n::UiText::Context {
                    key: "chat-compaction-failed",
                    ..
                })
            ),
            "and says it failed: {notice:?}"
        );
    }

    /// Compactions asked for are kept by task: compacting another task
    /// while one waits for its answer leaves the first one's Compacting on
    /// show, until that task's own answer.
    #[gpui::test]
    fn asked_compactions_are_kept_by_task(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        chat.update(cx, |this, cx| {
            this.set_active_session(summary("a", "A"), Vec::new(), HashMap::new(), cx);
            this.compact_now(cx);
            this.set_active_session(summary("b", "B"), Vec::new(), HashMap::new(), cx);
            this.compact_now(cx);
            assert!(this.compacting());
            this.set_active_session(summary("a", "A"), Vec::new(), HashMap::new(), cx);
            assert!(this.compacting(), "the first task still compacts");
            this.end_compaction_request("a");
            assert!(!this.compacting(), "until its answer");
            this.set_active_session(summary("b", "B"), Vec::new(), HashMap::new(), cx);
            assert!(this.compacting(), "which leaves the other's alone");
        });
    }

    /// A compaction a run starts on its own ends when the host says it
    /// failed or was stopped, not only when its summary lands. Each task
    /// keeps its own, so one under way still shows after leaving the task
    /// and coming back, and a run that ends takes its compaction with it.
    #[gpui::test]
    fn an_automatic_compaction_ends_however_it_ends(cx: &mut TestAppContext) {
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.active_runs.insert("s1".into(), "r1".into());
        });
        let deliver =
            |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext, event: AgentRunEvent| {
                chat.update(cx, |this, cx| {
                    this.handle_run_event("s1", "r1", event, cx);
                    cx.notify();
                });
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
            };
        deliver(&chat, cx, AgentRunEvent::Compacting);
        assert!(
            cx.debug_bounds("composer-compacting").is_some(),
            "under way"
        );
        deliver(&chat, cx, AgentRunEvent::CompactionStopped);
        assert!(
            cx.debug_bounds("composer-compacting").is_none(),
            "a failed or stopped compaction ends too"
        );

        deliver(&chat, cx, AgentRunEvent::Compacting);
        chat.update(cx, |this, cx| {
            this.clear_selected_session_presentation(cx);
            this.selected_session = Some("s2".into());
            assert!(!this.compacting(), "another task is not compacting");
            this.clear_selected_session_presentation(cx);
            this.selected_session = Some("s1".into());
            assert!(this.compacting(), "back on the task, it still is");
            // The host sends a compaction's end with another task open.
            this.clear_selected_session_presentation(cx);
            this.selected_session = Some("s2".into());
            this.handle_run_event("s1", "r1", AgentRunEvent::Compacted, cx);
            this.clear_selected_session_presentation(cx);
            this.selected_session = Some("s1".into());
            assert!(!this.compacting(), "an end heard elsewhere ends it here");
        });
        deliver(&chat, cx, AgentRunEvent::Compacting);
        deliver(
            &chat,
            cx,
            AgentRunEvent::Finished(AgentRunTerminal::Cancelled),
        );
        assert!(
            !chat.read_with(cx, |this, _| this.compacting()),
            "the run's end ends its compaction"
        );
        assert!(cx.debug_bounds("composer-compacting").is_none());
    }

    /// With nothing drafted, the round button dictates when it can, and is a
    /// muted Send that does nothing when it can't.
    #[gpui::test]
    fn the_round_button_waits_when_it_cannot_dictate(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = None;
            this.audio_caps.transcription = true;
        });
        use crate::ui::chat::composer::PrimaryAction;
        let action = |chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext| {
            chat.read_with(cx, |this, _| {
                this.primary_action(false, false, false, false, false)
            })
        };
        assert_eq!(action(&chat, cx), PrimaryAction::Dictate);
        chat.update(cx, |this, cx| {
            this.audio_caps.transcription = false;
            cx.notify();
        });
        assert_eq!(action(&chat, cx), PrimaryAction::Idle);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        press(cx, "send-message");
        assert!(
            chat.read_with(cx, |this, _| this.timeline.is_empty()
                && !this.session_setup_pending),
            "a muted Send sends nothing"
        );
    }

    /// The composer offers the model and integration chips; there is no
    /// approval-mode chip because every tool call runs without asking.
    #[gpui::test]
    fn composer_offers_no_approval_mode(cx: &mut TestAppContext) {
        let (_chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.models = vec!["voxtral-small-24b".to_string()];
            this.sync_sidebar(cx);
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("model-picker").is_some());
        assert!(cx.debug_bounds("mcp-menu").is_some());
        assert!(cx.debug_bounds("permission-mode-toggle").is_none());
    }

    /// A collapsed sidebar leaves a rail whose Maple mark shows it again;
    /// the expanded sidebar replaces the rail.
    #[gpui::test]
    fn collapsed_sidebar_rail_expands_it(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.set_sidebar_collapsed(true, cx);
        });
        cx.run_until_parked();
        let mark = cx.debug_bounds("show-sidebar").expect("the rail's mark");
        let rail = cx.debug_bounds("sidebar-rail").expect("the rail");
        let header = cx.debug_bounds("chat-header").expect("the header");
        assert_eq!(rail.top(), header.bottom());
        assert_eq!(rail.left(), px(0.));
        assert_eq!(rail.size.width, SIDEBAR_RAIL_WIDTH);
        assert_eq!(rail.bottom(), px(800.));
        assert!(mark.right() <= SIDEBAR_RAIL_WIDTH);

        press(cx, "show-sidebar");
        assert!(!cx.update(|_window, app| chat.read(app).sidebar_collapsed));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("show-sidebar").is_none());
    }

    /// Collapsing removes only the rest of the wordmark: the M keeps the
    /// same scale and origin, including device-pixel rounding.
    #[gpui::test]
    fn collapsed_sidebar_mark_matches_the_wordmark(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let wordmark = cx.debug_bounds("sidebar-wordmark").expect("wordmark");
        let wordmark_svg = include_str!("../../../assets/icons/maple-wordmark.svg");
        let mark_svg = include_str!("../../../assets/icons/maple-mark.svg");
        for svg in [wordmark_svg, mark_svg] {
            assert!(svg.contains("viewBox=\"0 0 248 50\""));
            assert!(svg.contains("transform=\"translate(0, 1.2)\""));
        }
        let m_path = wordmark_svg
            .split("<path ")
            .nth(1)
            .unwrap()
            .split("/>")
            .next()
            .unwrap();
        assert!(mark_svg.contains(m_path));
        chat.update(cx, |this, cx| this.set_sidebar_collapsed(true, cx));
        cx.run_until_parked();
        let mark = cx.debug_bounds("sidebar-rail-mark").expect("rail mark SVG");
        assert_eq!(mark, wordmark);

        press(cx, "show-sidebar");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("sidebar-wordmark"), Some(wordmark));
    }

    /// Draft project context stays with the composer in both pane layouts,
    /// while the shared trigger keeps pointer and shortcut menu behavior.
    #[gpui::test]
    fn draft_project_picker_stays_above_composer(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = None;
            this.project_label =
                "A very long project name that should stay inside the composer context row".into();
        });
        for has_history in [false, true] {
            for collapsed in [false, true] {
                for expanded in [false, true] {
                    for pending_create in [false, true] {
                        chat.update(cx, |this, cx| {
                            this.session_setup_pending = pending_create;
                            this.replace_timeline(if has_history {
                                vec![user_item("u1", "hi")]
                            } else {
                                Vec::new()
                            });
                            this.composer_expanded = expanded;
                            this.set_sidebar_collapsed(collapsed, cx);
                            cx.notify();
                        });
                        cx.run_until_parked();
                        let project = cx.debug_bounds("root-picker").expect("draft project");
                        let composer = cx.debug_bounds("composer-box").expect("composer");
                        // The box sits in its frame, under the strip.
                        let frame = cx.debug_bounds("composer-frame").expect("frame");
                        let header = cx.debug_bounds("chat-header").expect("header");
                        assert!(cx.debug_bounds("header-title").is_none());
                        assert!(
                            project.top() >= header.bottom(),
                            "history={has_history}, collapsed={collapsed}, expanded={expanded}, pending={pending_create}: project={project:?}, header={header:?}, composer={composer:?}"
                        );
                        assert_eq!(project.left(), composer.left());
                        assert!(project.bottom() <= frame.top());
                        assert!(frame.top() - project.bottom() <= px(12.));
                        assert!(project.right() <= composer.right());
                        assert!(composer.size.height > px(0.));
                        if expanded {
                            assert!(
                                composer.size.height > px(300.),
                                "expanded composer: {composer:?}"
                            );
                        }

                        press(cx, "root-picker");
                        assert_eq!(open_menu(&chat, cx), "Project");
                        let menu = cx.debug_bounds("project-menu").expect("project menu");
                        assert!(!menu.contains(&project.center()));
                        cx.simulate_keystrokes("escape");
                        assert_eq!(open_menu(&chat, cx), "");
                        cx.simulate_keystrokes("secondary-p");
                        assert_eq!(open_menu(&chat, cx), "Project");
                        cx.simulate_keystrokes("escape");
                    }
                }
            }
        }

        // Saved, the task keeps neither: the sidebar lists it under its
        // project, and the top bar carries no title.
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.replace_timeline(vec![user_item("u1", "hi")]);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("composer-box").is_some());
        for absent in ["root-picker", "header-title"] {
            assert!(cx.debug_bounds(absent).is_none(), "{absent}");
        }
    }

    /// On a paired computer the chip names the computer and the folder, whole
    /// while the row above the composer has room. When it does not, a long
    /// computer name gives way first, down to its first letters, then the
    /// folder. A short computer name is never the part that gives way.
    #[gpui::test]
    fn project_chip_shortens_the_computer_before_the_folder(cx: &mut TestAppContext) {
        const LONG_COMPUTER: &str = "A very long name for the paired computer in the studio";
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = None;
            this.project_label = "maple-dev-env".into();
        });
        let set = |cx: &mut gpui::VisualTestContext, computer: Option<&str>, folder: String| {
            chat.update(cx, |this, cx| {
                this.project_computer =
                    computer.map(|name| ProjectComputer::new(name.to_string().into(), &folder));
                this.project_label = folder.into();
                cx.notify();
            });
            cx.run_until_parked();
        };
        let bounds = |cx: &mut gpui::VisualTestContext, selector: &'static str| {
            cx.debug_bounds(selector).expect(selector)
        };
        cx.run_until_parked();
        let folder_alone = bounds(cx, "project-name").size.width;
        assert!(cx.debug_bounds("project-computer").is_none());

        // Room for both: neither is cut, however long the computer's name.
        set(cx, Some(LONG_COMPUTER), "maple-dev-env".into());
        let computer_whole = bounds(cx, "project-computer");
        let folder = bounds(cx, "project-name");
        assert!(computer_whole.size.width > px(200.), "{computer_whole:?}");
        assert!(
            (folder.size.width - folder_alone).abs() <= px(0.5),
            "{folder:?}"
        );
        assert!(computer_whole.right() < folder.left());

        // More text than the row holds: the chip stays inside the composer's
        // width, the computer keeps its first letters and the folder is cut.
        let long_folder = "a-very-long-project-folder-name-".repeat(8);
        set(cx, Some(LONG_COMPUTER), long_folder.clone());
        let chip = bounds(cx, "root-picker");
        let composer = bounds(cx, "composer-box");
        let computer = bounds(cx, "project-computer");
        let folder = bounds(cx, "project-name");
        assert!(chip.right() <= composer.right(), "{chip:?} in {composer:?}");
        assert!(
            (computer.size.width - px(64.)).abs() <= px(0.5),
            "{computer:?}"
        );
        assert!(folder.size.width > computer.size.width);
        assert!(folder.right() < chip.right());

        // A short computer name stays whole even then.
        set(cx, Some("Studio"), "maple-dev-env".into());
        let whole = bounds(cx, "project-computer").size.width;
        set(cx, Some("Studio"), long_folder);
        let chip = bounds(cx, "root-picker");
        let computer = bounds(cx, "project-computer");
        assert!(
            chip.right() <= bounds(cx, "composer-box").right(),
            "{chip:?}"
        );
        assert!(
            (computer.size.width - whole).abs() <= px(0.5),
            "{computer:?}"
        );
    }

    #[gpui::test]
    fn draft_project_context_fits_a_narrow_window(cx: &mut TestAppContext) {
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().flex().flex_col().child(self.chat.clone())
            }
        }
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_reduce_motion(true));
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            crate::desktop::register_key_bindings(cx);
            let backend = Arc::new(
                AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap(),
            );
            let mut chat = ChatScreen::new_without_start(backend, "user".into(), cx);
            chat.booting = false;
            chat.trust_prompts = false;
            chat.project_label =
                "A long project name that must fit in the row above a narrow composer".into();
            chat.sidebar
                .update(cx, |sidebar, _| sidebar.reset_persisted_for_test());
            chat
        });
        let (_host, cx) = cx.add_window_view(|_, _| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(640.), px(480.)));
        cx.update(|window, _| window.activate_window());
        for has_history in [false, true] {
            for collapsed in [false, true] {
                for expanded in [false, true] {
                    chat.update(cx, |this, cx| {
                        this.replace_timeline(if has_history {
                            vec![user_item("u1", "hi")]
                        } else {
                            Vec::new()
                        });
                        this.composer_expanded = expanded;
                        this.set_sidebar_collapsed(collapsed, cx);
                        cx.notify();
                    });
                    cx.run_until_parked();
                    let project = cx.debug_bounds("root-picker").expect("project");
                    let composer = cx.debug_bounds("composer-box").expect("composer");
                    let frame = cx.debug_bounds("composer-frame").expect("frame");
                    assert_eq!(project.left(), composer.left());
                    assert!(
                        project.right() <= composer.right(),
                        "history={has_history}, collapsed={collapsed}, expanded={expanded}: project={project:?}, composer={composer:?}"
                    );
                    assert!(project.bottom() <= frame.top());
                    assert!(frame.top() - project.bottom() <= px(12.));
                    assert!(composer.size.height > px(0.));
                    assert!(composer.bottom() <= px(480.));
                    assert!(cx.debug_bounds("header-title").is_none());
                    press(cx, "root-picker");
                    assert_eq!(open_menu(&chat, cx), "Project");
                    let menu = cx.debug_bounds("project-menu").expect("project menu");
                    assert!(!menu.contains(&project.center()));
                    assert!(menu.left() >= px(0.) && menu.right() <= px(640.));
                    cx.simulate_keystrokes("escape");
                }
            }
        }
    }

    /// The collapsed header keeps its commands before the loading slot in
    /// both pane layouts; expanding keeps only the toggle. A saved task's
    /// header names neither the task nor its folder. Beside traffic lights
    /// the toggle stays put and the logo sits under them; without them the
    /// logo moves up into their corner and the toolbar follows it.
    #[gpui::test]
    fn collapsed_sidebar_header_toolbar(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.selected_session = Some("s1".into());
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        for has_history in [false, true] {
            chat.update(cx, |this, cx| {
                this.replace_timeline(if has_history {
                    vec![user_item("u1", "hi")]
                } else {
                    Vec::new()
                });
                this.set_sidebar_collapsed(true, cx);
            });
            cx.run_until_parked();
            let toggle = cx.debug_bounds("header-sidebar-toggle").expect("toggle");
            let new_task = cx.debug_bounds("header-new-task").expect("new task");
            let slot = cx
                .debug_bounds("navigation-loading-slot")
                .expect("loading slot");
            for absent in ["header-title", "root-picker"] {
                assert!(cx.debug_bounds(absent).is_none(), "{absent}");
            }
            assert_eq!(
                cx.debug_bounds("sidebar-rail").unwrap().top(),
                cx.debug_bounds("chat-header").unwrap().bottom()
            );
            assert_eq!(toggle.left(), header_toolbar_left(0.));
            assert!(toggle.right() < new_task.left());
            assert!(new_task.right() < slot.left());
            assert!((toggle.center().y - slot.center().y).abs() <= px(0.5));
            let mark = cx.debug_bounds("show-sidebar").expect("mark");
            if crate::ui::titlebar::TRANSPARENT_TITLEBAR {
                assert!(mark.top() > toggle.bottom());
            } else {
                assert_eq!(mark.center().y, toggle.center().y);
                assert_eq!(mark.right() + px(4.), toggle.left());
            }

            press(cx, "header-sidebar-toggle");
            assert!(!cx.update(|_, app| chat.read(app).sidebar_collapsed));
            cx.run_until_parked();
            let expanded = cx.debug_bounds("header-sidebar-toggle").expect("toggle");
            assert_eq!(expanded.left(), header_toolbar_left(1.));
            assert_eq!((expanded.top(), expanded.size), (toggle.top(), toggle.size));
            let wordmark = cx.debug_bounds("sidebar-wordmark").expect("wordmark");
            if crate::ui::titlebar::TRANSPARENT_TITLEBAR {
                assert_eq!(expanded, toggle);
                assert!(wordmark.top() > expanded.bottom());
            } else {
                assert_eq!(wordmark.center().y, expanded.center().y);
                assert!(wordmark.right() < expanded.left());
            }
            assert!(cx.debug_bounds("header-new-task").is_none());
            for absent in ["header-title", "root-picker"] {
                assert!(cx.debug_bounds(absent).is_none(), "{absent}");
            }
            assert_eq!(
                cx.debug_bounds("navigation-loading-slot").unwrap().left(),
                SIDEBAR_WIDTH + px(16.)
            );
        }
    }

    /// The same header toggle survives either transition, in each state's
    /// place, and remains a keyboard target when expanded.
    #[gpui::test]
    fn collapsed_sidebar_toggle_keeps_its_bounds(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let toggle = cx
            .debug_bounds("header-sidebar-toggle")
            .expect("expanded toggle");
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        for key in ["enter", "space"] {
            composer.update(cx, |input, cx| input.set_text("Unsent draft", cx));
            cx.run_until_parked();
            cx.update(|window, app| window.focus(&composer_focus, app));
            for _ in 0..8 {
                cx.simulate_keystrokes("tab");
                if cx.update(|window, app| {
                    window
                        .focused(app)
                        .is_some_and(|focus| focus.tab_index == 3)
                }) {
                    break;
                }
            }
            assert_eq!(
                cx.update(|window, app| window.focused(app).unwrap().tab_index),
                3
            );
            cx.simulate_keystrokes(key);
            cx.update(|window, app| {
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse(key).unwrap(),
                    }),
                    app,
                );
            });
            cx.run_until_parked();
            assert!(cx.update(|_, app| chat.read(app).sidebar_collapsed));
            let collapsed = cx.debug_bounds("header-sidebar-toggle").expect("toggle");
            assert_eq!(collapsed.left(), header_toolbar_left(0.));
            assert_eq!(
                (collapsed.top(), collapsed.size),
                (toggle.top(), toggle.size)
            );
            assert_eq!(
                ["header-sidebar-toggle", "sidebar-toggle"]
                    .into_iter()
                    .filter(|selector| cx.debug_bounds(selector).is_some())
                    .count(),
                1
            );
            assert_eq!(composer.update(cx, |input, _| input.text()), "Unsent draft");
            press(cx, "header-sidebar-toggle");
            assert!(!cx.update(|_, app| chat.read(app).sidebar_collapsed));
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("header-sidebar-toggle"), Some(toggle));
            assert_eq!(
                ["header-sidebar-toggle", "sidebar-toggle"]
                    .into_iter()
                    .filter(|selector| cx.debug_bounds(selector).is_some())
                    .count(),
                1
            );
            assert!(cx.debug_bounds("header-new-task").is_none());
        }
        // An expanded-header press reaches the toggle rather than the
        // sidebar's drag region beneath it.
        press(cx, "header-sidebar-toggle");
        assert!(cx.update(|_, app| chat.read(app).sidebar_collapsed));
    }

    #[gpui::test]
    fn title_search_button_and_shortcut(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = (0..80)
                .map(|index| summary(&format!("s{index}"), "Task"))
                .collect();
            this.sync_sidebar(cx);
        });
        let focus = cx.update(|_, app| chat.read(app).sidebar.read(app).search_focus_handle(app));
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        for (trigger, collapsed) in [
            ("header-search", false),
            ("header-search", true),
            ("shortcut", false),
            ("shortcut", true),
        ] {
            chat.update(cx, |this, cx| this.set_sidebar_collapsed(collapsed, cx));
            cx.run_until_parked();
            assert!(cx.debug_bounds("header-search").is_some());
            assert!(cx.debug_bounds("sidebar-search-row").is_none());
            assert!(cx.debug_bounds("sidebar-search").is_none());
            if trigger == "shortcut" {
                chat.update(cx, |this, cx| {
                    this.sidebar.update(cx, |sidebar, cx| {
                        sidebar.list().scroll_to_reveal_item(70);
                        cx.notify();
                    })
                });
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                assert!(cx.debug_bounds("sidebar-search").is_none());
                cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                    "cmd-f"
                } else {
                    "ctrl-f"
                });
                cx.run_until_parked();
            } else {
                press(cx, trigger);
            }
            assert!(!cx.update(|_, app| chat.read(app).sidebar_collapsed));
            assert!(cx.debug_bounds("sidebar-search").is_some());
            assert!(cx.update(|window, _| focus.is_focused(window)));
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("header-search").is_some());
            assert!(cx.debug_bounds("sidebar-search-row").is_none());
            assert!(cx.debug_bounds("sidebar-search").is_none());
            assert!(!cx.update(|window, _| focus.is_focused(window)));
            assert!(cx.update(|window, _| composer_focus.is_focused(window)));
        }
    }

    #[gpui::test]
    fn sidebar_search_dismissal_keeps_pointer_targets_stable(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Alpha"), summary("s2", "Beta")];
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx)
            });
        });
        for (selector, menu) in [("view-options", "View"), ("menu-session-s2", "Task(s2)")] {
            press(cx, "header-search");
            let target = cx.debug_bounds(selector).expect("pointer target");
            cx.simulate_mouse_down(
                target.center(),
                gpui::MouseButton::Left,
                gpui::Modifiers::default(),
            );
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert!(cx.debug_bounds("sidebar-search").is_some());
            assert_eq!(cx.debug_bounds(selector), Some(target));
            cx.simulate_mouse_up(
                target.center(),
                gpui::MouseButton::Left,
                gpui::Modifiers::default(),
            );
            cx.run_until_parked();
            assert_eq!(open_menu(&chat, cx), menu);
            assert!(cx.debug_bounds("sidebar-search").is_none());
            cx.simulate_keystrokes("escape");
        }

        press(cx, "header-search");
        press(cx, "header-search");
        assert!(cx.debug_bounds("sidebar-search").is_some());

        // Releasing back over Search must finish the outside press too.
        let target = cx.debug_bounds("view-options").expect("filter trigger");
        let field = cx.debug_bounds("sidebar-search").expect("search field");
        cx.simulate_mouse_down(
            target.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.simulate_mouse_up(
            field.center(),
            gpui::MouseButton::Left,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        assert_eq!(open_menu(&chat, cx), "");
        assert!(cx.debug_bounds("sidebar-search").is_none());

        press(cx, "header-search");
        let folder = cx.debug_bounds("folder-/tmp/proj").expect("folder header");
        let at = gpui::point(folder.left() + px(60.), folder.center().y);
        cx.simulate_mouse_move(at, None, gpui::Modifiers::default());
        cx.simulate_mouse_down(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        cx.simulate_mouse_up(at, gpui::MouseButton::Right, gpui::Modifiers::default());
        cx.run_until_parked();
        assert_eq!(open_menu(&chat, cx), "ProjectMenu(/tmp/proj)");
        assert!(cx.debug_bounds("sidebar-search").is_none());
    }

    #[gpui::test]
    fn sidebar_search_empty_escape_with_application_vim(cx: &mut TestAppContext) {
        use crate::ui::chat::navigation::ChatRegion;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.set_application_vim_enabled(true, cx);
            this.application_vim.region = ChatRegion::Sidebar;
        });
        press(cx, "header-search");
        assert!(cx.debug_bounds("sidebar-search").is_some());
        let search = cx.update(|_, app| chat.read(app).sidebar.read(app).inputs()[0].clone());
        cx.simulate_keystrokes("i j k l");
        assert_eq!(search.read_with(cx, |input, _| input.text()), "ijkl");
        cx.simulate_keystrokes("backspace backspace backspace backspace");
        assert_eq!(search.read_with(cx, |input, _| input.text()), "");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("sidebar-search").is_none());
        assert!(cx.update(|window, app| {
            chat.read(app)
                .application_focus
                .as_ref()
                .unwrap()
                .is_focused(window)
        }));
    }

    #[gpui::test]
    fn sidebar_search_survives_its_fields_menu(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Alpha"), summary("s2", "Beta")];
            this.sync_sidebar(cx);
        });
        let input = cx.update(|_, app| chat.read(app).sidebar.read(app).inputs()[0].clone());
        let focus = cx.update(|_, app| input.read(app).focus_handle(app));
        for text in ["", "alpha"] {
            press(cx, "header-search");
            cx.update(|_, app| {
                app.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
            });
            let field = cx.debug_bounds("sidebar-search").expect("search field");
            cx.simulate_mouse_down(
                field.center(),
                gpui::MouseButton::Right,
                gpui::Modifiers::default(),
            );
            cx.simulate_mouse_up(
                field.center(),
                gpui::MouseButton::Right,
                gpui::Modifiers::default(),
            );
            cx.run_until_parked();
            assert!(input.read_with(cx, |input, _| input.menu_open()));
            assert!(!cx.update(|window, _| focus.is_focused(window)));
            assert!(cx.debug_bounds("sidebar-search").is_some());
            press(cx, "text-input-paste");
            assert!(!input.read_with(cx, |input, _| input.menu_open()));
            assert_eq!(input.read_with(cx, |input, _| input.text()), text);
            assert!(cx.debug_bounds("sidebar-search").is_some());
            assert!(cx.update(|window, _| focus.is_focused(window)));
            assert_eq!(
                chat.update(cx, |this, cx| this.sidebar_active(cx)),
                if text.is_empty() { vec![0, 1] } else { vec![0] }
            );
            cx.simulate_click(gpui::point(px(40.), px(700.)), gpui::Modifiers::default());
            cx.run_until_parked();
            assert!(!cx.update(|window, _| focus.is_focused(window)));
            assert_eq!(
                cx.debug_bounds("sidebar-search").is_some(),
                !text.is_empty()
            );
        }
        press(cx, "search-clear");
        assert!(cx.debug_bounds("sidebar-search").is_none());
        assert_eq!(
            chat.update(cx, |this, cx| this.sidebar_active(cx)),
            vec![0, 1]
        );
    }

    #[gpui::test]
    fn empty_sidebar_keeps_controls_without_task_guidance(cx: &mut TestAppContext) {
        let (_chat, cx) = chat_window(cx, |_, _| {});
        assert!(cx.debug_bounds("sidebar-empty").is_none());
        for selector in ["new-task", "projects-header", "open-settings"] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }
    }

    #[gpui::test]
    fn projects_filter_opens_from_keyboard_and_restores_focus(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        for key in ["enter", "space"] {
            cx.update(|window, app| window.focus(&composer_focus, app));
            for _ in 0..8 {
                cx.simulate_keystrokes("tab");
                if cx.update(|window, app| {
                    window
                        .focused(app)
                        .is_some_and(|focus| focus.tab_index == 5)
                }) {
                    break;
                }
            }
            let filter_focus = cx.update(|window, app| window.focused(app).unwrap());
            assert_eq!(filter_focus.tab_index, 5);
            cx.simulate_keystrokes(key);
            cx.update(|window, app| {
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse(key).unwrap(),
                    }),
                    app,
                );
            });
            cx.run_until_parked();
            assert_eq!(open_menu(&chat, cx), "View");
            assert!(cx.debug_bounds("sidebar-group").is_some());
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert_eq!(open_menu(&chat, cx), "");
            assert!(cx.update(|window, _| filter_focus.is_focused(window)));
        }
    }

    #[gpui::test]
    fn settings_menu_routes_usage_account_settings_and_feedback(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |_, _| {});
        let usage_requests = Rc::new(Cell::new(0));
        let account_requests = Rc::new(Cell::new(0));
        let settings_requests = Rc::new(Cell::new(0));
        let usage_observed = usage_requests.clone();
        let account_observed = account_requests.clone();
        let settings_observed = settings_requests.clone();
        let _usage = cx.update(|_, app| {
            app.subscribe(
                &chat,
                move |_, request: &OpenSettingsSection, _| match request.0 {
                    Section::Usage => usage_observed.set(usage_observed.get() + 1),
                    Section::Account => account_observed.set(account_observed.get() + 1),
                    section => panic!("unexpected settings section: {section:?}"),
                },
            )
        });
        let _settings = cx.update(|_, app| {
            app.subscribe(&chat, move |_, _: &OpenSettings, _| {
                settings_observed.set(settings_observed.get() + 1);
            })
        });
        // Both an unavailable meter and a loaded plan keep Usage reachable.
        for plan in [
            None,
            Some(crate::billing::PlanUsage {
                product_name: None,
                reset_at: None,
                plan_label: "Pro".into(),
                percent_used: 42,
                resets_label: "tomorrow".into(),
                credit_balance: None,
            }),
        ] {
            let available = plan.is_some();
            chat.update(cx, |this, cx| {
                this.sidebar_plan = plan;
                cx.notify();
            });
            press(cx, "open-settings");
            assert_eq!(cx.debug_bounds("settings-usage-meter").is_some(), available);
            assert_eq!(
                cx.debug_bounds("settings-usage-unavailable").is_some(),
                !available
            );
            assert!(cx.debug_bounds("settings-menu").is_some());
            assert!(cx.debug_bounds("settings-menu-usage").is_some());
            press(cx, "settings-menu-usage");
            assert!(cx.debug_bounds("settings-menu").is_none());
        }
        assert_eq!(usage_requests.get(), 2);
        press(cx, "open-settings");
        assert!(
            cx.debug_bounds("settings-menu-account").unwrap().top()
                < cx.debug_bounds("settings-menu-all").unwrap().top()
        );
        press(cx, "settings-menu-account");
        assert_eq!(account_requests.get(), 1);
        assert!(cx.debug_bounds("settings-menu").is_none());
        press(cx, "open-settings");
        press(cx, "settings-menu-all");
        assert_eq!(settings_requests.get(), 1);
        assert!(cx.debug_bounds("settings-menu").is_none());
        press(cx, "open-settings");
        press(cx, "send-feedback");
        assert!(chat.read_with(cx, |this, _| this.feedback.is_some()));
        assert!(cx.debug_bounds("settings-menu").is_none());
        cx.simulate_keystrokes("escape");
        assert!(chat.read_with(cx, |this, _| this.feedback.is_none()));
    }

    #[gpui::test]
    fn settings_menu_keyboard_works_in_expanded_and_collapsed_sidebar(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |_, _| {});
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        for collapsed in [false, true] {
            chat.update(cx, |this, cx| this.set_sidebar_collapsed(collapsed, cx));
            cx.update(|window, app| window.focus(&composer_focus, app));
            cx.run_until_parked();
            // Walk the real tab order rather than depending on hidden controls.
            for _ in 0..8 {
                cx.simulate_keystrokes("tab");
                if cx.update(|window, app| {
                    window
                        .focused(app)
                        .is_some_and(|focus| focus.tab_index == 6)
                }) {
                    break;
                }
            }
            let settings_focus = cx.update(|window, app| window.focused(app).unwrap());
            assert_eq!(settings_focus.tab_index, 6);
            cx.simulate_keystrokes("enter");
            cx.update(|window, app| {
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                        keystroke: gpui::Keystroke::parse("enter").unwrap(),
                    }),
                    app,
                );
            });
            cx.run_until_parked();
            let menu = cx.debug_bounds("settings-menu").expect("settings menu");
            let trigger = cx.debug_bounds("open-settings").expect("settings trigger");
            assert!(
                menu.bottom() <= trigger.top(),
                "menu opens above its footer"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.debug_bounds("settings-menu").is_none());
            assert!(cx.update(|window, _| settings_focus.is_focused(window)));
            assert_eq!(
                chat.read_with(cx, |this, _| this.sidebar_collapsed),
                collapsed
            );
        }
    }

    #[gpui::test]
    fn title_search_button_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |_, _| {});
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        let search = cx.update(|_, app| chat.read(app).sidebar.read(app).inputs()[0].clone());
        let search_focus =
            cx.update(|_, app| chat.read(app).sidebar.read(app).search_focus_handle(app));
        for collapsed in [false, true] {
            for key in ["enter", "space"] {
                chat.update(cx, |this, cx| this.set_sidebar_collapsed(collapsed, cx));
                composer.update(cx, |input, cx| input.set_text("Unsent draft", cx));
                cx.update(|window, app| window.focus(&composer_focus, app));
                cx.run_until_parked();
                for _ in 0..8 {
                    cx.simulate_keystrokes("tab");
                    if cx.update(|window, app| {
                        window
                            .focused(app)
                            .is_some_and(|focus| focus.tab_index == 4)
                    }) {
                        break;
                    }
                }
                assert_eq!(
                    cx.update(|window, app| window.focused(app).unwrap().tab_index),
                    4
                );
                cx.simulate_keystrokes(key);
                assert_eq!(composer.update(cx, |input, _| input.text()), "Unsent draft");
                cx.update(|window, app| {
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                            keystroke: gpui::Keystroke::parse(key).unwrap(),
                        }),
                        app,
                    );
                });
                cx.run_until_parked();
                assert!(!cx.update(|_, app| chat.read(app).sidebar_collapsed));
                assert!(cx.update(|window, _| search_focus.is_focused(window)));
                cx.simulate_keystrokes("f i l t e r space j k l");
                assert_eq!(search.read_with(cx, |input, _| input.text()), "filter jkl");
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert_eq!(search.read_with(cx, |input, _| input.text()), "");
                assert!(cx.debug_bounds("sidebar-search").is_some());
                assert!(cx.update(|window, _| search_focus.is_focused(window)));
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(cx.debug_bounds("sidebar-search").is_none());
                assert!(cx.update(|window, _| composer_focus.is_focused(window)));
            }
        }
        press(cx, "header-search");
        cx.simulate_input("filter");
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.run_until_parked();
        assert_eq!(search.read_with(cx, |input, _| input.text()), "filter");
        assert!(cx.debug_bounds("sidebar-search").is_some());
        cx.update(|window, app| window.focus(&search_focus, app));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(search.read_with(cx, |input, _| input.text()), "");
        assert!(cx.debug_bounds("sidebar-search").is_some());
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.run_until_parked();
        assert!(cx.debug_bounds("sidebar-search").is_none());
        assert!(cx.debug_bounds("sidebar-search-row").is_none());
        assert!(cx.debug_bounds("header-search").is_some());
    }

    /// The header's New task button starts the same draft as the sidebar.
    #[gpui::test]
    fn collapsed_sidebar_header_starts_a_draft(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "One", "/work/alpha")];
            this.project_root = Some("/work/alpha".to_string());
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.sync_sidebar(cx);
            this.set_sidebar_collapsed(true, cx);
        });
        press(cx, "header-new-task");
        chat.update(cx, |this, _| {
            assert!(this.sidebar_collapsed);
            assert_eq!(this.selected_session, None);
            assert!(this.timeline.is_empty());
            assert!(!this.session_setup_pending);
            assert_eq!(this.sessions.len(), 1);
            assert_eq!(this.project_root.as_deref(), Some("/work/alpha"));
        });
    }

    /// Tab reaches both header buttons; Enter and Space activate on release
    /// without forwarding a character to the composer.
    #[gpui::test]
    fn collapsed_sidebar_header_buttons_take_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary_at("s1", "One", "/work/alpha")];
            this.project_root = Some("/work/alpha".to_string());
            this.sync_sidebar(cx);
        });
        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        for (tab_index, new_task) in [(3, false), (5, true)] {
            for key in ["enter", "space"] {
                chat.update(cx, |this, cx| {
                    this.selected_session = Some("s1".to_string());
                    this.composer_draft_target = crate::settings::ComposerDraftTarget::Session {
                        id: "s1".to_string(),
                    };
                    this.draft = false;
                    this.replace_timeline(vec![user_item("u1", "hi")]);
                    this.sync_sidebar(cx);
                    this.set_sidebar_collapsed(true, cx);
                    cx.notify();
                });
                composer.update(cx, |input, cx| input.set_text("Unsent draft", cx));
                cx.run_until_parked();
                cx.update(|window, app| window.focus(&composer_focus, app));
                // Walk the real tab order: the composer's own controls come
                // before the sidebar's.
                for _ in 0..8 {
                    cx.simulate_keystrokes("tab");
                    if cx.update(|window, app| {
                        window
                            .focused(app)
                            .is_some_and(|focus| focus.tab_index == tab_index)
                    }) {
                        break;
                    }
                }
                let button_focus = cx.update(|window, app| window.focused(app).unwrap());
                assert_eq!(button_focus.tab_index, tab_index, "Tab reaches the button");
                cx.simulate_keystrokes("shift-tab");
                assert_eq!(
                    cx.update(|window, app| window.focused(app).unwrap().tab_index),
                    tab_index - 1
                );
                cx.simulate_keystrokes("tab");

                cx.simulate_keystrokes(key);
                assert_eq!(composer.update(cx, |input, _| input.text()), "Unsent draft");
                assert_eq!(
                    cx.update(|window, app| window.focused(app)),
                    Some(button_focus),
                    "key-down keeps focus on the button"
                );
                cx.update(|window, app| {
                    let keystroke = gpui::Keystroke::parse(key).unwrap();
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                        app,
                    );
                });
                cx.run_until_parked();
                chat.update(cx, |this, _| {
                    assert_eq!(
                        this.sidebar_collapsed, new_task,
                        "{key} activates the button"
                    );
                    assert_eq!(this.draft, new_task);
                    assert_eq!(
                        this.selected_session.as_deref(),
                        if new_task { None } else { Some("s1") }
                    );
                    assert_eq!(this.timeline.is_empty(), new_task);
                    assert_eq!(this.sessions.len(), 1);
                    assert_eq!(this.project_root.as_deref(), Some("/work/alpha"));
                    assert_eq!(
                        this.composer_draft_for_test(
                            &crate::settings::ComposerDraftTarget::Session { id: "s1".into() }
                        ),
                        Some("Unsent draft")
                    );
                });
                assert_eq!(
                    composer.update(cx, |input, _| input.text()),
                    if new_task { "" } else { "Unsent draft" }
                );
            }
        }
    }

    /// Tab reaches the rail's mark, and Enter or Space on it shows the
    /// sidebar.
    #[gpui::test]
    fn collapsed_sidebar_rail_mark_takes_the_keyboard(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let composer = cx.update(|_window, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_window, app| composer.read(app).focus_handle(app));
        for key in ["enter", "space"] {
            chat.update(cx, |this, cx| this.set_sidebar_collapsed(true, cx));
            cx.run_until_parked();
            cx.update(|window, app| window.focus(&composer_focus, app));
            // Past the composer's own controls to the mark, which holds the
            // search field's place in the tab order.
            for _ in 0..8 {
                cx.simulate_keystrokes("tab");
                if cx.update(|window, app| {
                    window
                        .focused(app)
                        .is_some_and(|focus| focus.tab_index == 2)
                }) {
                    break;
                }
            }
            assert!(!cx.update(|window, _| composer_focus.is_focused(window)));

            // A keyboard click lands on the key's release.
            cx.simulate_keystrokes(key);
            cx.update(|window, app| {
                let keystroke = gpui::Keystroke::parse(key).unwrap();
                window.dispatch_event(
                    gpui::PlatformInput::KeyUp(gpui::KeyUpEvent { keystroke }),
                    app,
                );
            });
            assert!(
                !cx.update(|_window, app| chat.read(app).sidebar_collapsed),
                "{key} on the mark shows the sidebar"
            );
        }
    }

    /// Issue #997: a second press on the button that opened a menu closes
    /// it. Before, the menu's outside-press handler closed it on the way
    /// down and the button's click opened it again.
    #[gpui::test]
    fn test_a_second_press_on_each_trigger_closes_its_menu(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.models = vec!["voxtral-small-24b".to_string()];
            this.sync_sidebar(cx);
        });
        for (trigger, menu) in [
            ("view-options", "View"),
            ("menu-session-s1", "Task(s1)"),
            ("model-picker", "Model"),
            ("mcp-menu", "Integrations"),
            ("permission-mode-menu", "Mode"),
            ("composer-add", "Attach"),
            ("root-picker", "Project"),
        ] {
            if trigger == "root-picker" {
                // The folder picker is a new task's.
                chat.update(cx, |this, cx| {
                    this.selected_session = None;
                    cx.notify();
                });
            }
            press(cx, trigger);
            assert_eq!(open_menu(&chat, cx), menu, "{trigger} opens its menu");
            press(cx, trigger);
            assert_eq!(
                open_menu(&chat, cx),
                "",
                "a second press on {trigger} closes it"
            );
        }
    }

    /// One menu at a time: pressing another menu's button closes the open
    /// menu, whichever view owns either of them.
    #[gpui::test]
    fn test_opening_a_menu_closes_the_open_one(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::SidebarView;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.models = vec!["voxtral-small-24b".to_string()];
            // Keep the composer below the right-opening task menu. This
            // checks switching between visible triggers, not clicking through
            // an occluding menu onto the centered empty-task composer.
            this.replace_timeline(vec![user_item("existing-message", "Earlier message")]);
            this.sync_sidebar(cx);
        });
        for (first, then, open) in [
            ("view-options", "model-picker", "Model"),
            ("menu-session-s1", "model-picker", "Model"),
            ("model-picker", "menu-session-s1", "Task(s1)"),
            ("model-picker", "view-options", "View"),
            ("menu-session-s1", "view-options", "View"),
            ("view-options", "mcp-menu", "Integrations"),
        ] {
            press(cx, first);
            if first == "menu-session-s1" && then == "model-picker" {
                let menu = cx.debug_bounds("task-menu-s1").expect("task menu");
                let model = cx.debug_bounds("model-picker").expect("model picker");
                assert!(
                    !menu.contains(&model.center()),
                    "the second trigger is visible"
                );
            }
            press(cx, then);
            assert_eq!(open_menu(&chat, cx), open, "{first} then {then}");
            chat.update(cx, |this, cx| {
                this.popup.close(cx);
                this.sidebar
                    .update(cx, |sidebar, cx| sidebar.close_popups(cx));
            });
        }

        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.set_view(SidebarView::default(), cx)
        });
        // With a task menu open, the folder has no strip. An outside
        // press closes the menu and still reaches the folder underneath.
        press(cx, "menu-session-s1");
        // As in press(), a cached view may need one extra paint for bounds.
        let header = (0..2)
            .find_map(|_| {
                cx.update(|window, _| window.refresh());
                cx.run_until_parked();
                cx.debug_bounds("folder-/tmp/proj")
            })
            .expect("folder header");
        assert!(cx.debug_bounds("menu-project-/tmp/proj").is_none());
        cx.simulate_click(
            gpui::point(header.right() - px(30.), header.center().y),
            gpui::Modifiers::default(),
        );
        assert_eq!(open_menu(&chat, cx), "", "the first click closes the menu");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-s1").is_none(), "the folder folded");
        press(cx, "menu-project-/tmp/proj");
        assert_eq!(open_menu(&chat, cx), "ProjectMenu(/tmp/proj)");
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.close_popups(cx);
            sidebar.set_project_expanded("/tmp/proj", Some(true), cx);
        });

        // A menu opened without the pointer closes the open one too: it
        // takes the focus. The project menu is a new task's.
        chat.update(cx, |this, cx| {
            this.selected_session = None;
            cx.notify();
        });
        press(cx, "menu-session-s1");
        cx.simulate_keystrokes("secondary-p");
        assert_eq!(open_menu(&chat, cx), "Project");
    }

    /// Task actions open toward the main pane, keeping the task list visible.
    /// A press on an item still reaches the intended action.
    #[gpui::test]
    fn test_a_press_on_a_menu_item_reaches_the_item(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![
                summary("s1", "One"),
                summary("s2", "Two"),
                summary("s3", "Three"),
            ];
            this.sync_sidebar(cx);
        });
        press(cx, "menu-session-s1");
        let trigger = cx.debug_bounds("menu-session-s1").expect("s1's button");
        let beneath = cx.debug_bounds("menu-session-s2").expect("s2's button");
        let rename = cx.debug_bounds("rename-task-s1").expect("s1's Rename item");
        assert!(
            rename.left() >= trigger.left(),
            "the menu opens to the right of its trigger"
        );
        assert!(
            !rename.contains(&beneath.center()),
            "the menu leaves the next task's controls visible"
        );
        cx.simulate_click(rename.center(), gpui::Modifiers::default());
        assert_eq!(open_menu(&chat, cx), "", "s2's menu did not open");
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        assert!(
            matches!(
                sidebar.update(cx, |sidebar, _| sidebar.rename_target()),
                Some(RenameTarget::Task(ref target)) if target == "s1"
            ),
            "the press ran s1's Rename"
        );
    }

    /// A new task's project menu closes on a press outside it, like every
    /// other menu. It used to stay open.
    #[gpui::test]
    fn test_the_project_menu_closes_on_an_outside_press(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            // The folder picker is a new task's; a saved one has none.
            this.selected_session = None;
            this.recent_roots = vec![recent_root(&absolute_fixture_root("one"))];
            this.sync_sidebar(cx);
        });
        press(cx, "root-picker");
        assert_eq!(open_menu(&chat, cx), "Project");
        cx.simulate_click(gpui::point(px(900.), px(500.)), gpui::Modifiers::default());
        assert_eq!(open_menu(&chat, cx), "");
    }

    /// A saved task has no folder picker, so choosing a project from it
    /// starts a new task with the menu open on that task's chip. While a
    /// first send is creating its task, the task stays and no menu opens.
    #[gpui::test]
    fn choose_project_on_a_saved_task_opens_the_picker_in_a_new_task(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.recent_roots = vec![recent_root(&absolute_fixture_root("one"))];
            this.replace_timeline(vec![user_item("u1", "hi")]);
            this.sync_sidebar(cx);
        });
        assert!(cx.debug_bounds("root-picker").is_none());
        let choose = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                chat.update(app, |this, cx| {
                    this.execute_command(commands::ChatCommand::ChooseProject, window, cx)
                })
            });
            cx.run_until_parked();
        };

        chat.update(cx, |this, _| this.session_setup_pending = true);
        choose(cx);
        assert_eq!(open_menu(&chat, cx), "");
        chat.update(cx, |this, _| {
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            this.session_setup_pending = false;
        });

        choose(cx);
        chat.update(cx, |this, _| {
            assert_eq!(this.selected_session, None);
            assert!(this.draft);
        });
        assert_eq!(open_menu(&chat, cx), "Project");
        let project = cx.debug_bounds("root-picker").expect("draft project");
        let composer = cx.debug_bounds("composer-box").expect("composer");
        assert!(project.bottom() <= composer.top());
        assert!(cx.debug_bounds("project-menu").is_some());
    }

    /// Folder browsing is a separate modal; typing and Enter stay out of
    /// the composer and never select a project until Use folder succeeds.
    #[gpui::test]
    fn test_the_project_path_field_keeps_its_typing(cx: &mut TestAppContext) {
        let (chat, cx) = remote_folder_window(cx, |_, _| {});
        chat.update(cx, |this, cx| this.choose_root_dialog(cx));
        cx.run_until_parked();
        let dialog = chat.update(cx, |this, _| this.project_folder_dialog.clone().unwrap());
        let input = dialog.update(cx, |this, _| this.path_input.clone());
        let handle = cx.update(|_, app| input.read(app).focus_handle(app));
        assert_eq!(cx.update(|window, app| window.focused(app)), Some(handle));
        input.update(cx, |input, cx| input.clear(cx));
        cx.simulate_input("relative");
        assert_eq!(input.update(cx, |input, _| input.text()), "relative");
        let composer = chat.update(cx, |this, _| this.composer.clone().expect("composer"));
        assert_eq!(composer.update(cx, |composer, _| composer.text()), "");
        assert_eq!(open_menu(&chat, cx), "");
        cx.simulate_keystrokes("enter");
        chat.update(cx, |this, _| {
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert!(this.project_folder_dialog.is_some());
        });
    }

    #[gpui::test]
    fn test_escape_in_the_path_field_closes_the_folder_dialog(cx: &mut TestAppContext) {
        let (chat, cx) = remote_folder_window(cx, |_, _| {});
        let composer = chat.update(cx, |this, cx| {
            this.composer.clone().unwrap().read(cx).focus_handle(cx)
        });
        cx.update(|window, app| window.focus(&composer, app));
        chat.update(cx, |this, cx| this.choose_root_dialog(cx));
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        assert!(chat.update(cx, |this, _| this.project_folder_dialog.is_none()));
        assert_eq!(cx.update(|window, app| window.focused(app)), Some(composer));
    }

    #[gpui::test]
    fn test_application_vim_leaves_folder_path_typing_alone(cx: &mut TestAppContext) {
        let (chat, cx) =
            remote_folder_window(cx, |this, cx| this.set_application_vim_enabled(true, cx));
        chat.update(cx, |this, cx| this.choose_root_dialog(cx));
        cx.run_until_parked();
        let dialog = chat.update(cx, |this, _| this.project_folder_dialog.clone().unwrap());
        let input = dialog.update(cx, |this, _| this.path_input.clone());
        input.update(cx, |input, cx| input.clear(cx));
        cx.simulate_keystrokes("l o g g i n g");
        assert_eq!(input.update(cx, |input, _| input.text()), "logging");
    }

    #[gpui::test]
    fn folder_dialog_blocks_chat_navigation_shortcuts(cx: &mut TestAppContext) {
        let (chat, cx) = remote_folder_window(cx, |_, _| {});
        chat.update(cx, |this, cx| this.choose_root_dialog(cx));
        cx.run_until_parked();
        let shortcut = if cfg!(target_os = "macos") {
            "cmd-n cmd-p cmd-k"
        } else {
            "ctrl-n ctrl-p ctrl-k"
        };
        cx.simulate_keystrokes(shortcut);
        chat.update(cx, |this, _| {
            assert_eq!(this.selected_session.as_deref(), Some("s1"));
            assert!(this.project_folder_dialog.is_some());
            assert!(this.popup.open_key().is_none());
        });
    }

    /// A frame that reuses a cached view leaves its nodes out of the tree
    /// update, so an accessibility client must see the view render every
    /// frame. `Window::is_a11y_active` stays false on the test platform, so
    /// both branches are chosen here directly.
    #[gpui::test]
    fn cached_views_render_every_frame_for_accessibility(cx: &mut TestAppContext) {
        use std::{cell::Cell, rc::Rc};

        struct Counted(Rc<Cell<usize>>);
        impl Render for Counted {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                self.0.set(self.0.get() + 1);
                div().size_full()
            }
        }
        struct Host {
            view: Entity<Counted>,
            a11y_active: bool,
        }
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(crate::ui::chat::embed_cached_view(
                    self.view.clone(),
                    gpui::StyleRefinement::default().size_full(),
                    self.a11y_active,
                ))
            }
        }

        for (a11y_active, extra_renders) in [(false, 0), (true, 2)] {
            let renders = Rc::new(Cell::new(0));
            let view = cx.new(|_| Counted(renders.clone()));
            let (host, window) = cx.add_window_view(|_, _| Host { view, a11y_active });
            window.run_until_parked();
            let first_frame = renders.get();
            assert!(first_frame > 0);
            for _ in 0..2 {
                host.update(window, |_, cx| cx.notify());
                window.run_until_parked();
            }
            assert_eq!(
                renders.get(),
                first_frame + extra_renders,
                "a11y_active = {a11y_active}"
            );
        }
    }

    /// The native accessibility builder rejects two focused nodes in one
    /// frame. A cached modal must acquire focus before the background starts
    /// prepainting, not later when its cached subtree first renders.
    #[gpui::test]
    fn folder_dialog_takes_focus_before_background_prepaint(cx: &mut TestAppContext) {
        use std::{cell::RefCell, rc::Rc};

        struct FocusProbeHost {
            chat: Entity<ChatScreen>,
            observed: Rc<RefCell<Vec<Option<gpui::FocusHandle>>>>,
        }
        impl Render for FocusProbeHost {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let observed = self.observed.clone();
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        gpui::canvas(
                            move |_, window, cx| {
                                observed.borrow_mut().push(window.focused(cx));
                            },
                            |_, _, _, _| {},
                        )
                        .h(px(1.))
                        .w_full(),
                    )
                    .child(self.chat.clone())
            }
        }

        cx.executor().allow_parking();
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            crate::desktop::register_key_bindings(cx);
            let backend = Arc::new(AgentBackend::for_remote_test("peer").unwrap());
            let mut chat = ChatScreen::new_without_start(backend, "user".into(), cx);
            chat.booting = false;
            chat.trust_prompts = false;
            chat.draft = true;
            chat.fill_empty_composer("Keep this draft", cx);
            chat
        });
        let composer = chat.update(cx, |this, cx| {
            this.composer.as_ref().unwrap().read(cx).focus_handle(cx)
        });
        let observed = Rc::new(RefCell::new(Vec::new()));
        let probe = observed.clone();
        let (_host, cx) = cx.add_window_view(|window, cx| {
            window.focus(&composer, cx);
            FocusProbeHost {
                chat: chat.clone(),
                observed: probe,
            }
        });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        for _ in 0..2 {
            observed.borrow_mut().clear();
            let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
            sidebar.update(cx, |_, cx| cx.emit(SidebarEvent::ChooseProject));
            cx.run_until_parked();
            let path = chat.update(cx, |this, cx| {
                this.project_folder_dialog
                    .as_ref()
                    .unwrap()
                    .read(cx)
                    .path_input
                    .read(cx)
                    .focus_handle(cx)
            });
            assert!(!observed.borrow().is_empty());
            assert!(
                observed
                    .borrow()
                    .iter()
                    .all(|focus| focus.as_ref() == Some(&path)),
                "the background must see the modal focus from its first prepaint"
            );
            cx.simulate_keystrokes("escape");
            assert_eq!(
                cx.update(|window, cx| window.focused(cx)),
                Some(composer.clone())
            );
            chat.update(cx, |this, cx| {
                assert!(this.project_folder_dialog.is_none());
                assert!(this.draft);
                assert_eq!(this.composer_text(cx).as_deref(), Some("Keep this draft"));
            });
        }
    }

    #[gpui::test]
    fn test_the_folder_path_context_menu_takes_its_presses(cx: &mut TestAppContext) {
        let (chat, cx) = remote_folder_window(cx, |_, _| {});
        chat.update(cx, |this, cx| this.choose_root_dialog(cx));
        cx.run_until_parked();
        let dialog = chat.update(cx, |this, _| this.project_folder_dialog.clone().unwrap());
        let input = dialog.update(cx, |this, _| this.path_input.clone());
        input.update(cx, |input, cx| input.clear(cx));
        cx.simulate_input("/tmp/somewhere");
        let field = cx.debug_bounds("project-folder-path").expect("path field");
        for item in ["text-input-select-all", "text-input-cut"] {
            cx.simulate_mouse_down(
                field.center(),
                gpui::MouseButton::Right,
                gpui::Modifiers::default(),
            );
            cx.simulate_mouse_up(
                field.center(),
                gpui::MouseButton::Right,
                gpui::Modifiers::default(),
            );
            let row = cx.debug_bounds(item).expect("the field's menu row");
            cx.simulate_click(row.center(), gpui::Modifiers::default());
            assert!(chat.update(cx, |this, _| this.project_folder_dialog.is_some()));
        }
        assert_eq!(input.update(cx, |input, _| input.text()), "");
    }

    fn identical_path_project_catalog() -> Arc<Vec<computers::Computer>> {
        Arc::new(
            [
                (None, "This computer", "Local project"),
                (Some("east"), "East computer", "East project"),
                (Some("west"), "West computer", "West project"),
            ]
            .into_iter()
            .map(|(computer, label, name)| computers::Computer {
                key: computer.map(str::to_string),
                label: label.into(),
                backend: None,
                host_epoch: 0,
                project_names: HashMap::new(),
                projects: vec![computers::Project {
                    path: "/shared".into(),
                    label: name.into(),
                }],
                sessions: vec![summary_at("same-id", "Existing task", "/shared")],
                activity: TaskActivity::default(),
                pinned: Vec::new(),
                loading: false,
                error: None,
            })
            .collect(),
        )
    }

    /// A scoped paired view keeps its selected organization instead of
    /// forcing status sections; changing it preserves pinned membership.
    #[gpui::test]
    fn test_paired_scoped_sidebar_preserves_selected_grouping(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use crate::settings::{SidebarGroup, SidebarView};
        use sidebar::SidebarSection;
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.sessions = vec![
                summary_at("pinned", "Pinned", "/shared"),
                summary_at("active", "Active", "/shared"),
                summary_at("settled", "Settled", "/shared"),
                summary_at("other", "Other project", "/other"),
            ];
            this.sessions[2].state = AgentTaskState::Settled;
            this.apply_recent_roots(vec![named_root("/shared", "Local project", 1)], cx);
            this.set_computers(identical_path_project_catalog(), cx);
            this.sync_sidebar(cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_pinned_tasks_for_test(vec!["pinned".into()]);
                sidebar.set_project_filter(Some("/shared".into()), cx);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::Status,
                        ..SidebarView::default()
                    },
                    cx,
                );
                assert_eq!(sidebar.active_rows(), [1]);
                assert_eq!(sidebar.settled_rows(), [2]);
                assert_eq!(sidebar.pinned_rows(), [0]);
                assert!(sidebar.grouped_project_names().is_empty());
                sidebar.set_view(SidebarView::default(), cx);
                assert_eq!(sidebar.grouped_project_names(), ["Local project"]);
                assert_eq!(sidebar.section_rows(SidebarSection::Project(0)), [1, 2]);
                assert_eq!(sidebar.pinned_rows(), [0]);
                sidebar.set_view(
                    SidebarView {
                        group: SidebarGroup::List,
                        ..SidebarView::default()
                    },
                    cx,
                );
                assert_eq!(sidebar.section_rows(SidebarSection::List), [1, 2]);
                assert_eq!(sidebar.pinned_rows(), [0]);
            });
        });
    }

    fn inactive_task_window(
        cx: &mut TestAppContext,
    ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
        chat_window(cx, |this, cx| {
            this.selected_session = None;
            this.draft = true;
            this.project_root = Some("/shared".into());
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx);
            });
            this.sessions = vec![summary_at("same-id", "Existing task", "/shared")];
            this.apply_recent_roots(vec![named_root("/shared", "Local project", 1)], cx);
            set_computer_snapshots(this, identical_path_project_catalog(), cx);
            this.composer.as_ref().unwrap().update(cx, |input, cx| {
                input.set_text("Keep my draft", cx);
            });
        })
    }

    #[gpui::test]
    fn inactive_task_hover_controls_are_scoped_and_do_not_navigate(cx: &mut TestAppContext) {
        use crate::settings::SidebarItemKey;
        use crate::ui::chat::computers::{TaskAction, TaskActionRequest};
        use std::cell::RefCell;
        use std::rc::Rc;

        let (chat, cx) = inactive_task_window(cx);
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let generation = chat.update(cx, |this, _| this.selection_generation);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let observed = requests.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&chat, move |_, request: &TaskActionRequest, _| {
                observed.borrow_mut().push(request.clone());
            })
        });
        let navigation = Rc::new(RefCell::new(Vec::new()));
        let observed = navigation.clone();
        let _navigation = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                if matches!(event, SidebarEvent::Navigate(_) | SidebarEvent::Select(_)) {
                    observed.borrow_mut().push(event.clone());
                }
            })
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let own = cx
            .debug_bounds("menu-session-same-id")
            .expect("local task menu");
        let east = cx
            .debug_bounds("menu-session-computer-task-Some(\"east\")-same-id")
            .expect("inactive task menu before selection");
        let west = cx
            .debug_bounds("menu-session-computer-task-Some(\"west\")-same-id")
            .expect("other inactive task menu before selection");
        assert_ne!(own.center(), east.center());
        assert_ne!(east.center(), west.center());
        for selector in [
            "rename-session-computer-task-Some(\"east\")-same-id",
            "step-session-computer-task-Some(\"east\")-same-id",
            "rename-session-computer-task-Some(\"west\")-same-id",
            "step-session-computer-task-Some(\"west\")-same-id",
        ] {
            assert!(cx.debug_bounds(selector).is_some(), "{selector}");
        }
        press(cx, "menu-session-computer-task-Some(\"east\")-same-id");
        press(cx, "rename-task-computer-task-Some(\"east\")-same-id");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.rename_target()),
            Some(RenameTarget::OtherTask(Arc::new(SidebarItemKey {
                computer: Some("east".into()),
                id: "same-id".into(),
            })))
        );
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("East task renamed");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        press(cx, "step-session-computer-task-Some(\"west\")-same-id");
        cx.run_until_parked();
        let requests = requests.borrow();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].target.computer.as_deref(), Some("east"));
        assert_eq!(requests[0].target.id, "same-id");
        assert!(
            matches!(&requests[0].action, TaskAction::Rename(name) if name == "East task renamed")
        );
        assert_eq!(requests[1].target.computer.as_deref(), Some("west"));
        assert_eq!(requests[1].target.id, "same-id");
        assert!(matches!(
            requests[1].action,
            TaskAction::SetState(AgentTaskState::Settled)
        ));
        assert!(navigation.borrow().is_empty());
        chat.update(cx, |this, cx| {
            assert!(this.draft);
            assert!(this.selected_session.is_none());
            assert_eq!(this.project_root.as_deref(), Some("/shared"));
            assert_eq!(this.selection_generation, generation);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
    }

    #[gpui::test]
    fn inactive_task_delete_confirms_on_the_visible_screen(cx: &mut TestAppContext) {
        use crate::settings::SidebarItemKey;
        use crate::ui::chat::computers::{TaskAction, TaskActionRequest};
        use std::cell::RefCell;
        use std::rc::Rc;

        let (chat, cx) = inactive_task_window(cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let observed = requests.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&chat, move |_, request: &TaskActionRequest, _| {
                observed.borrow_mut().push(request.clone());
            })
        });
        press(cx, "menu-session-computer-task-Some(\"east\")-same-id");
        press(cx, "delete-task-computer-task-Some(\"east\")-same-id");
        cx.run_until_parked();
        let target = SidebarItemKey {
            computer: Some("east".into()),
            id: "same-id".into(),
        };
        chat.update(cx, |this, _| {
            assert_eq!(
                this.confirm,
                Some(dialogs::ConfirmDialog::DeleteComputerTask {
                    target: target.clone(),
                    title: "Existing task".into(),
                })
            );
            assert!(this.selected_session.is_none());
        });
        assert!(
            requests.borrow().is_empty(),
            "opening confirmation performs no mutation"
        );
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let requests = requests.borrow();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].target, target);
        assert!(matches!(requests[0].action, TaskAction::Delete));
        chat.update(cx, |this, cx| {
            assert!(this.confirm.is_none());
            assert!(this.draft);
            assert!(this.selected_session.is_none());
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
    }

    #[gpui::test]
    fn hovered_checkbox_starts_selection_without_navigation(cx: &mut TestAppContext) {
        use crate::settings::SidebarItemKey;
        use std::cell::RefCell;
        use std::rc::Rc;

        let (chat, cx) = inactive_task_window(cx);
        chat.update(cx, |this, cx| {
            set_computer_snapshots(this, identical_path_project_catalog(), cx);
            let mut computers = this.computers.as_ref().clone();
            let east = computers
                .iter_mut()
                .find(|computer| computer.key.as_deref() == Some("east"))
                .expect("east fixture");
            east.activity.running.insert("same-id".into());
            assert_eq!(east.activity.of("same-id"), Some(SessionActivity::Running));
            set_computer_snapshots(this, Arc::new(computers), cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let navigation = Rc::new(RefCell::new(Vec::new()));
        let observed = navigation.clone();
        let _navigation = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                if matches!(event, SidebarEvent::Navigate(_) | SidebarEvent::Select(_)) {
                    observed.borrow_mut().push(event.clone());
                }
            })
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let checkbox = cx
            .debug_bounds("select-session-computer-task-Some(\"east\")-same-id")
            .expect("running grouped-task checkbox");
        cx.simulate_mouse_move(checkbox.center(), None, gpui::Modifiers::default());
        cx.run_until_parked();
        let checkbox = cx
            .debug_bounds("select-session-computer-task-Some(\"east\")-same-id")
            .expect("hovered grouped-task checkbox");
        cx.simulate_click(checkbox.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(navigation.borrow().is_empty());
        chat.update(cx, |this, cx| {
            assert_eq!(
                this.sidebar.read(cx).selected_task_targets(),
                [SidebarItemKey {
                    computer: Some("east".into()),
                    id: "same-id".into()
                }]
            );
            assert!(this.draft);
            assert!(this.selected_session.is_none());
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
    }

    #[gpui::test]
    fn bulk_selection_ranges_and_confirmation_are_computer_scoped(cx: &mut TestAppContext) {
        use crate::settings::SidebarItemKey;
        use crate::ui::chat::computers::BulkTaskDeleteRequest;
        use std::cell::RefCell;
        use std::rc::Rc;

        let (chat, cx) = inactive_task_window(cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let observed = requests.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&chat, move |_, request: &BulkTaskDeleteRequest, _| {
                observed.borrow_mut().push(request.clone());
            })
        });
        let navigation = Rc::new(RefCell::new(Vec::new()));
        let observed = navigation.clone();
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let _navigation = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                if matches!(event, SidebarEvent::Navigate(_) | SidebarEvent::Select(_)) {
                    observed.borrow_mut().push(event.clone());
                }
            })
        });

        // Start with a checkbox, then use the visible range. Headings do not
        // participate and the same task UUID on three hosts stays three keys.
        press(cx, "select-session-same-id");
        cx.run_until_parked();
        press(cx, "select-session-computer-task-Some(\"east\")-same-id");
        cx.run_until_parked();
        let west = cx
            .debug_bounds("computer-task-Some(\"west\")-same-id")
            .expect("west task row");
        cx.simulate_click(
            west.center(),
            gpui::Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        cx.run_until_parked();
        assert!(navigation.borrow().is_empty());
        press(cx, "delete-selected-tasks");
        cx.run_until_parked();
        let expected = vec![
            SidebarItemKey {
                computer: None,
                id: "same-id".into(),
            },
            SidebarItemKey {
                computer: Some("east".into()),
                id: "same-id".into(),
            },
            SidebarItemKey {
                computer: Some("west".into()),
                id: "same-id".into(),
            },
        ];
        chat.update(cx, |this, cx| {
            assert_eq!(
                this.confirm,
                Some(dialogs::ConfirmDialog::DeleteTasks {
                    targets: expected.clone(),
                })
            );
            assert_eq!(
                this.messages
                    .get(
                        "chat-delete-selected-tasks-description",
                        [("count", 3.into())],
                    )
                    .as_ref(),
                "This will permanently delete 3 tasks. This cannot be undone."
            );
            assert!(this.draft);
            assert!(this.selected_session.is_none());
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
        assert!(requests.borrow().is_empty());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            requests.borrow().as_slice(),
            [BulkTaskDeleteRequest { targets: expected }]
        );
        chat.update(cx, |this, cx| {
            assert!(this.confirm.is_none());
            assert!(this.draft);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
        // The viewer owns completion; selection stays put until confirmed
        // deletions return from their respective owners.
        assert!(cx.debug_bounds("task-selection-bar").is_some());
    }

    #[gpui::test]
    fn escape_cancels_bulk_confirmation_then_clears_selection(cx: &mut TestAppContext) {
        use crate::ui::chat::computers::BulkTaskDeleteRequest;
        use std::cell::RefCell;
        use std::rc::Rc;

        let (_chat, cx) = inactive_task_window(cx);
        let requests = Rc::new(RefCell::new(Vec::new()));
        let observed = requests.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&_chat, move |_, request: &BulkTaskDeleteRequest, _| {
                observed.borrow_mut().push(request.clone());
            })
        });
        press(cx, "select-session-same-id");
        cx.run_until_parked();
        press(cx, "delete-selected-tasks");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        _chat.update(cx, |this, _| assert!(this.confirm.is_none()));
        assert!(cx.debug_bounds("task-selection-bar").is_some());
        assert!(requests.borrow().is_empty());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("task-selection-bar").is_none());
        assert!(cx.debug_bounds("select-session-same-id").is_some());
        _chat.update(cx, |this, cx| {
            assert!(this.draft);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
        });
    }

    #[gpui::test]
    fn inactive_project_rename_controls_are_scoped_and_do_not_navigate(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.selected_session = None;
            this.draft = true;
            this.project_root = Some("/shared".into());
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx);
            });
            this.sessions = vec![summary_at("same-id", "Existing task", "/shared")];
            this.apply_recent_roots(vec![named_root("/shared", "Local project", 1)], cx);
            set_computer_snapshots(this, identical_path_project_catalog(), cx);
            this.composer
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("Keep my draft", cx));
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let generation = chat.update(cx, |this, _| this.selection_generation);
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = events.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                observed.borrow_mut().push(event.clone());
            })
        });
        sidebar.update(cx, |sidebar, _| {
            for computer in [Some("east"), Some("west")] {
                let target = ProjectTarget {
                    computer: computer.map(str::to_string),
                    path: "/shared".into(),
                };
                let labels = sidebar.project_menu_labels_for_test(&target);
                assert_eq!(labels.first().map(String::as_str), Some("Rename project"));
                assert!(labels.iter().all(|label| matches!(
                    label.as_str(),
                    "Rename project" | "Move up" | "Move down"
                )));
            }
            let local = ProjectTarget {
                computer: None,
                path: "/shared".into(),
            };
            let own_menu = sidebar.project_menu_labels_for_test(&local);
            assert!(own_menu.contains(&"Rename project".to_string()));
            assert!(own_menu.contains(&"Open folder".to_string()));
            assert!(own_menu.contains(&"Remove project".to_string()));
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let local = cx
            .debug_bounds("folder-/shared")
            .expect("local project row");
        let east = cx
            .debug_bounds("folder-computer-east-/shared")
            .expect("east project row");
        let west = cx
            .debug_bounds("folder-computer-west-/shared")
            .expect("west project row");
        assert_ne!(local.center(), east.center());
        assert_ne!(east.center(), west.center());
        for selector in [
            "menu-project-/shared",
            "menu-project-computer-east-/shared",
            "menu-project-computer-west-/shared",
        ] {
            assert!(
                cx.debug_bounds(selector).is_some(),
                "distinct overflow control: {selector}"
            );
        }
        press(cx, "menu-project-computer-east-/shared");
        assert!(
            cx.debug_bounds("rename-project-computer-east-/shared")
                .is_some()
        );
        assert!(
            cx.debug_bounds("open-project-computer-east-/shared")
                .is_none()
        );
        assert!(cx.debug_bounds("remove-project-/shared").is_none());
        press(cx, "rename-project-computer-east-/shared");
        assert_eq!(
            sidebar.update(cx, |sidebar, _| sidebar.rename_target()),
            Some(RenameTarget::Project(ProjectTarget {
                computer: Some("east".into()),
                path: "/shared".into(),
            }))
        );
        cx.simulate_keystrokes("secondary-a");
        cx.simulate_input("East renamed inline");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let events = events.borrow();
        let renames = events
            .iter()
            .filter_map(|event| match event {
                SidebarEvent::RenameProject(request) => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(renames.len(), 1);
        assert_eq!(
            renames[0].target,
            ProjectTarget {
                computer: Some("east".into()),
                path: "/shared".into()
            }
        );
        assert_eq!(renames[0].name, "East renamed inline");
        assert!(!events.iter().any(|event| matches!(
            event,
            SidebarEvent::Navigate(_)
                | SidebarEvent::Select(_)
                | SidebarEvent::RemoveRoot(_)
                | SidebarEvent::SetTrust { .. }
                | SidebarEvent::ChooseProject
        )));
        chat.update(cx, |this, cx| {
            assert!(this.draft);
            assert!(this.selected_session.is_none());
            assert_eq!(this.project_root.as_deref(), Some("/shared"));
            assert_eq!(this.selection_generation, generation);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my draft"));
            assert!(this.timeline.is_empty());
            assert_eq!(this.sidebar.read(cx).root_name("/shared"), "Local project");
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&ProjectTarget {
                    computer: Some("east".into()),
                    path: "/shared".into()
                }),
                "East renamed inline"
            );
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&ProjectTarget {
                    computer: Some("west".into()),
                    path: "/shared".into()
                }),
                "West project"
            );
        });
    }

    #[gpui::test]
    fn inactive_project_rename_previews_and_failures_are_isolated_by_computer(
        cx: &mut TestAppContext,
    ) {
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.selected_session = Some("same-id".into());
            this.project_root = Some("/shared".into());
            this.sessions = vec![summary_at("same-id", "Existing task", "/shared")];
            this.apply_recent_roots(vec![named_root("/shared", "Local project", 1)], cx);
            this.replace_timeline(vec![user_item("existing-message", "Keep the conversation")]);
            this.set_computers(identical_path_project_catalog(), cx);
            this.composer
                .clone()
                .unwrap()
                .update(cx, |input, cx| input.set_text("Keep my reply", cx));
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let generation = chat.update(cx, |this, _| this.selection_generation);
        let east = ProjectTarget {
            computer: Some("east".into()),
            path: "/shared".into(),
        };
        let west = ProjectTarget {
            computer: Some("west".into()),
            path: "/shared".into(),
        };
        let events = Rc::new(RefCell::new(Vec::new()));
        let observed = events.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                observed.borrow_mut().push(event.clone());
            })
        });
        sidebar.update(cx, |sidebar, cx| {
            for (target, name) in [(&east, "East preview"), (&west, "West preview")] {
                sidebar.begin_rename(RenameTarget::Project(target.clone()), cx);
                sidebar
                    .inputs()
                    .last()
                    .unwrap()
                    .clone()
                    .update(cx, |input, cx| input.set_text(name, cx));
                sidebar.commit_rename(cx);
            }
            assert_eq!(sidebar.project_name_for_test(&east), "East preview");
            assert_eq!(sidebar.project_name_for_test(&west), "West preview");
            assert_eq!(sidebar.root_name("/shared"), "Local project");
            sidebar.begin_rename(RenameTarget::Project(east.clone()), cx);
            assert!(
                sidebar.rename_target().is_none(),
                "a pending target cannot be renamed twice"
            );
        });
        chat.update(cx, |this, cx| {
            let mut catalog = this.computers.as_ref().clone();
            catalog[2].projects[0].label = "West confirmed by owner".into();
            this.set_computers(Arc::new(catalog), cx);
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&west),
                "West preview"
            );
            this.finish_project_rename(east.clone(), Err("East is unavailable".into()), cx);
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&east),
                "East project"
            );
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&west),
                "West preview",
                "failure only removes its own overlay"
            );
            this.finish_project_rename(west.clone(), Ok(()), cx);
            assert_eq!(
                this.sidebar.read(cx).project_name_for_test(&west),
                "West confirmed by owner"
            );
            assert_eq!(this.sidebar.read(cx).root_name("/shared"), "Local project");
            assert_eq!(this.selected_session.as_deref(), Some("same-id"));
            assert_eq!(this.project_root.as_deref(), Some("/shared"));
            assert_eq!(this.selection_generation, generation);
            assert_eq!(this.composer_text(cx).as_deref(), Some("Keep my reply"));
            assert_eq!(this.timeline[0].id, "existing-message");
        });
        cx.run_until_parked();
        let events = events.borrow();
        let renames = events
            .iter()
            .filter_map(|event| match event {
                SidebarEvent::RenameProject(request) => Some(request),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(renames.len(), 2);
        assert_eq!(renames[0].target, east);
        assert_eq!(renames[1].target, west);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, SidebarEvent::Navigate(_) | SidebarEvent::Select(_)))
        );
        assert!(events.iter().any(|event| matches!(event, SidebarEvent::Notice(message) if message.resolve().as_ref() == "East is unavailable")));
    }

    /// A task's rename ends when its field loses focus or the pointer
    /// presses anywhere outside it, and keeps what was typed, as Enter
    /// does: a click anywhere else never leaves the row stuck in its
    /// field. Escape still discards it.
    #[gpui::test]
    fn test_a_task_rename_commits_when_the_user_leaves_it(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One"), summary("s2", "Two")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let sent = |cx: &mut gpui::VisualTestContext| {
            sidebar.update(cx, |sidebar, _| sidebar.renames_sent().to_vec())
        };
        let rename = |cx: &mut gpui::VisualTestContext, typed: &str| {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.begin_rename(RenameTarget::Task("s1".into()), cx)
            });
            cx.run_until_parked();
            cx.simulate_input(typed);
        };
        let ended = |cx: &mut gpui::VisualTestContext| {
            sidebar.update(cx, |sidebar, _| sidebar.rename_target().is_none())
        };

        // Escape, then focus moving on: nothing is sent.
        rename(cx, "Discarded");
        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| sidebar.update(cx, |sidebar, cx| sidebar.focus_search(window, cx)));
        cx.run_until_parked();
        assert!(ended(cx));
        assert!(sent(cx).is_empty(), "Escape discards the rename");

        // Focus moving away commits what was typed, once.
        rename(cx, "Moved");
        cx.update(|window, cx| sidebar.update(cx, |sidebar, cx| sidebar.focus_search(window, cx)));
        cx.run_until_parked();
        assert!(ended(cx), "focus leaving ends the rename");
        assert_eq!(sent(cx), vec![("s1".to_string(), "Moved".to_string())]);

        // A press on another row, which takes no focus, commits too.
        rename(cx, "Pressed");
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let other_row = cx.debug_bounds("menu-session-s2").expect("s2's row");
        let on_row = other_row.center() - gpui::point(gpui::px(80.), gpui::px(0.));
        cx.simulate_mouse_down(on_row, gpui::MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_up(on_row, gpui::MouseButton::Left, gpui::Modifiers::default());
        cx.run_until_parked();
        assert!(ended(cx), "a press outside the field ends the rename");
        assert_eq!(sent(cx).len(), 2, "one request per rename");
        assert_eq!(sent(cx)[1], ("s1".to_string(), "Pressed".to_string()));
    }

    /// Under Application Vim, the Escape that leaves the field discards the
    /// rename before focus moves on, so the move commits nothing.
    #[gpui::test]
    fn test_application_vim_escape_discards_a_task_rename(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
            this.set_application_vim_enabled(true, cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.begin_rename(RenameTarget::Task("s1".into()), cx)
        });
        cx.run_until_parked();
        cx.simulate_input("Changed");
        // The first Escape leaves Insert; the next leaves the field.
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();
        assert!(sidebar.update(cx, |sidebar, _| sidebar.rename_target().is_none()));
        assert!(
            sidebar.update(cx, |sidebar, _| sidebar.renames_sent().is_empty()),
            "Escape discards the rename"
        );
    }

    /// The field's own right-click menu (Paste, Cut) keeps the rename open;
    /// it ends only once the user really leaves.
    #[gpui::test]
    fn test_a_task_rename_survives_its_fields_menu(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.begin_rename(RenameTarget::Task("s1".into()), cx)
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let field = cx.debug_bounds("rename-field").expect("the rename field");
        cx.simulate_mouse_down(
            field.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::default(),
        );
        cx.simulate_mouse_up(
            field.center(),
            gpui::MouseButton::Right,
            gpui::Modifiers::default(),
        );
        cx.run_until_parked();
        let input = sidebar.update(cx, |sidebar, _| sidebar.inputs().last().cloned());
        assert!(
            input.is_some_and(|input| input.read_with(cx, |input, _| input.menu_open())),
            "the field's menu opened"
        );
        assert!(
            sidebar.update(cx, |sidebar, _| sidebar.rename_target().is_some()),
            "the field's menu keeps the rename open"
        );
        assert!(sidebar.update(cx, |sidebar, _| sidebar.renames_sent().is_empty()));
    }

    /// A task's rename opens with the old name selected, so typing replaces
    /// it, and the row drops its hover actions while it is a text field.
    #[gpui::test]
    fn test_a_task_rename_opens_selected_without_hover_actions(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        let rename_button = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            cx.debug_bounds("rename-session-s1")
        };
        assert!(
            rename_button(cx).is_some(),
            "a listed row has its hover actions"
        );

        sidebar.update(cx, |sidebar, cx| {
            sidebar.begin_rename(RenameTarget::Task("s1".into()), cx)
        });
        cx.run_until_parked();
        assert!(rename_button(cx).is_none(), "a row being renamed has none");
        cx.simulate_input("Fresh");
        let field = sidebar.update(cx, |sidebar, _| sidebar.inputs().last().cloned());
        assert_eq!(
            field.map(|field| field.read_with(cx, |field, _| field.text())),
            Some("Fresh".to_string()),
            "typing replaces the selected old name"
        );

        chat.update(cx, |this, cx| this.cancel_rename(cx));
        assert!(rename_button(cx).is_some(), "the actions come back after");
    }

    /// The folder menu focuses its inline rename. Enter, focus leaving,
    /// and an outside click commit; Escape cancels before focus moves.
    #[gpui::test]
    fn test_a_project_rename_ends_in_its_folder_header(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(cx, "rename-keyboard", Vec::new());
        let root = mcp_project("rename-keyboard");
        let roots = register_test_project(&backend, &root);
        let (chat, cx) = chat_window_in(cx, backend.clone(), |this, cx| {
            this.project_root = Some(root.clone());
            this.sessions = vec![
                summary_at("s1", "One", &root),
                summary_at("s2", "Two", &root),
            ];
            this.apply_recent_roots(roots, cx);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.set_view(crate::settings::SidebarView::default(), cx)
            });
        });
        let sidebar = chat.update(cx, |this, _| this.sidebar.clone());
        // GPUI's debug selector API takes static strings.
        let menu: &'static str = Box::leak(format!("menu-project-{root}").into_boxed_str());
        let rename: &'static str = Box::leak(format!("rename-project-{root}").into_boxed_str());
        for ending in ["escape", "enter", "focus-out", "outside-click"] {
            let before = sidebar.update(cx, |sidebar, _| sidebar.root_name(&root));
            press(cx, menu);
            press(cx, rename);
            assert!(
                matches!(sidebar.update(cx, |sidebar, _| sidebar.rename_target()),
                Some(RenameTarget::Project(target)) if target.path == root)
            );
            let input = sidebar.update(cx, |sidebar, _| sidebar.inputs().last().unwrap().clone());
            assert!(
                cx.update(|window, app| input.read(app).focus_handle(app).is_focused(window)),
                "the menu transfers focus to the folder field"
            );
            let typed = format!("Project {ending}");
            cx.simulate_input(&typed);
            assert_eq!(
                input.read_with(cx, |input, _| input.text()),
                typed,
                "typing replaces the selected project name"
            );
            match ending {
                "escape" | "enter" => cx.simulate_keystrokes(ending),
                "focus-out" => cx.update(|window, app| {
                    sidebar.update(app, |sidebar, cx| sidebar.focus_search(window, cx))
                }),
                "outside-click" => {
                    cx.update(|window, _| window.refresh());
                    cx.run_until_parked();
                    let task = cx.debug_bounds("menu-session-s2").expect("the other task");
                    let point = task.center() - gpui::point(px(80.), px(0.));
                    cx.simulate_mouse_down(
                        point,
                        gpui::MouseButton::Left,
                        gpui::Modifiers::default(),
                    );
                    cx.simulate_mouse_up(
                        point,
                        gpui::MouseButton::Left,
                        gpui::Modifiers::default(),
                    );
                }
                _ => unreachable!(),
            }
            cx.run_until_parked();
            assert!(
                sidebar.update(cx, |sidebar, _| sidebar.rename_target().is_none()),
                "{ending}"
            );
            if ending == "escape" {
                cx.update(|window, app| {
                    sidebar.update(app, |sidebar, cx| sidebar.focus_search(window, cx))
                });
                cx.run_until_parked();
                assert_eq!(
                    sidebar.update(cx, |sidebar, _| sidebar.root_name(&root)),
                    before
                );
                assert!(!sidebar.update(cx, |sidebar, _| sidebar.project_rename_pending(&root)));
            } else {
                wait_until(&chat, cx, "project name committed", |this| {
                    this.recent_roots.iter().any(|project| {
                        project.path == root && project.name == typed && project.name_revision > 0
                    })
                });
                assert_eq!(
                    sidebar.update(cx, |sidebar, _| sidebar.root_name(&root)),
                    typed
                );
            }
        }
        let owner = backend.clone();
        let roots = await_backend_result(&backend, async move {
            owner
                .list_projects(
                    "user",
                    crate::backend::ProjectPageRequest {
                        cursor: None,
                        limit: 50,
                    },
                )
                .await
                .map(|page| {
                    page.projects
                        .into_iter()
                        .map(sidebar::project_from_summary)
                        .collect::<Vec<_>>()
                })
        });
        assert_eq!(
            roots
                .iter()
                .find(|project| project.path == root)
                .unwrap()
                .name,
            "Project outside-click"
        );
    }

    #[gpui::test]
    fn project_rename_preview_survives_refresh_until_the_owner_commits(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(cx, "rename-preview", Vec::new());
        let root = mcp_project("rename-preview");
        let roots = register_test_project(&backend, &root);
        let (chat, cx) = chat_window_in(cx, backend.clone(), |this, cx| {
            this.project_root = Some(root.clone());
            this.sessions = vec![summary_at("s1", "One", &root)];
            this.apply_recent_roots(roots.clone(), cx);
        });
        chat.update(cx, |this, cx| {
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.begin_rename(
                    RenameTarget::Project(ProjectTarget {
                        computer: None,
                        path: root.clone(),
                    }),
                    cx,
                );
                let input = sidebar.inputs().last().unwrap().clone();
                input.update(cx, |input, cx| input.set_text("Optimistic owner name", cx));
                sidebar.commit_rename(cx);
                assert!(sidebar.project_rename_pending(&root));
                assert_eq!(sidebar.root_name(&root), "Optimistic owner name");
                sidebar.begin_rename(
                    RenameTarget::Project(ProjectTarget {
                        computer: None,
                        path: root.clone(),
                    }),
                    cx,
                );
                assert!(
                    sidebar.rename_target().is_none(),
                    "cannot start a second rename while pending"
                );
            });
            // A refresh or unrelated task update must not flash the old name
            // while its owner is still acknowledging the rename.
            this.sync_sidebar(cx);
            this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: roots.clone(),
                },
                cx,
            );
            assert_eq!(
                this.sidebar.read(cx).root_name(&root),
                "Optimistic owner name"
            );
            this.refresh_project_caption(cx);
            assert_eq!(this.project_label.as_ref(), "Optimistic owner name");
            assert_eq!(
                this.computer_snapshot("This computer".into(), cx)
                    .projects
                    .iter()
                    .find(|project| project.path == root)
                    .unwrap()
                    .label
                    .as_ref(),
                "Optimistic owner name"
            );
        });
        wait_until(&chat, cx, "optimistic name confirmed by owner", |this| {
            this.recent_roots.iter().any(|project| {
                project.path == root
                    && project.name == "Optimistic owner name"
                    && project.name_revision > 0
            })
        });
        chat.update(cx, |this, cx| {
            assert!(!this.sidebar.read(cx).project_rename_pending(&root));
            assert_eq!(
                this.sidebar.read(cx).root_name(&root),
                "Optimistic owner name"
            );
            assert_eq!(this.project_label.as_ref(), "Optimistic owner name");
        });
        let owner = backend.clone();
        let persisted = await_backend_result(&backend, async move {
            owner
                .list_projects(
                    "user",
                    crate::backend::ProjectPageRequest {
                        cursor: None,
                        limit: 50,
                    },
                )
                .await
                .map(|page| {
                    page.projects
                        .into_iter()
                        .map(sidebar::project_from_summary)
                        .collect::<Vec<_>>()
                })
        });
        assert_eq!(
            persisted
                .iter()
                .find(|project| project.path == root)
                .unwrap()
                .name,
            "Optimistic owner name"
        );
    }

    #[gpui::test]
    fn failed_project_rename_reverts_to_the_latest_pushed_owner_name(cx: &mut TestAppContext) {
        let backend = backend_with_mcp_servers(cx, "rename-rejected", Vec::new());
        let root = mcp_project("rename-rejected");
        let roots = register_test_project(&backend, &root);
        let (chat, cx) = chat_window_in(cx, backend.clone(), |this, cx| {
            this.project_root = Some(root.clone());
            this.sessions = vec![summary_at("s1", "One", &root)];
            this.apply_recent_roots(roots, cx);
        });
        chat.update(cx, |this, cx| {
            let invalid_name = "x".repeat(129);
            this.sidebar.update(cx, |sidebar, cx| {
                sidebar.begin_rename(
                    RenameTarget::Project(ProjectTarget {
                        computer: None,
                        path: root.clone(),
                    }),
                    cx,
                );
                let input = sidebar.inputs().last().unwrap().clone();
                input.update(cx, |input, cx| input.set_text(&invalid_name, cx));
                sidebar.commit_rename(cx);
                assert!(sidebar.project_rename_pending(&root));
                assert_eq!(sidebar.root_name(&root), invalid_name);
            });
            // Let a different controller's successful rename reach the owner,
            // then deliver its push before pumping this UI's failed response.
            let owner = backend.clone();
            let path = root.clone();
            let current = await_backend_result(&backend, async move {
                owner
                    .rename_project_root("user", path, "Concurrent owner name".into())
                    .await
            });
            assert!(this.apply_service_event(
                AgentServiceEvent::ProjectsChanged {
                    user_id: "user".into(),
                    roots: vec![current],
                },
                cx
            ));
            this.sync_sidebar(cx);
            assert_eq!(
                this.sidebar.read(cx).root_name(&root),
                invalid_name,
                "pending preview survives the push"
            );
        });
        wait_until(&chat, cx, "invalid rename rejected", |this| {
            this.notice
                .as_ref()
                .is_some_and(|notice| notice.resolve().contains("128"))
        });
        chat.update(cx, |this, cx| {
            assert!(!this.sidebar.read(cx).project_rename_pending(&root));
            assert_eq!(
                this.sidebar.read(cx).root_name(&root),
                "Concurrent owner name"
            );
            assert_eq!(this.project_label.as_ref(), "Concurrent owner name");
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "Concurrent owner name"
            );
        });
        let owner = backend.clone();
        let persisted = await_backend_result(&backend, async move {
            owner
                .list_projects(
                    "user",
                    crate::backend::ProjectPageRequest {
                        cursor: None,
                        limit: 50,
                    },
                )
                .await
                .map(|page| {
                    page.projects
                        .into_iter()
                        .map(sidebar::project_from_summary)
                        .collect::<Vec<_>>()
                })
        });
        assert_eq!(
            persisted
                .iter()
                .find(|project| project.path == root)
                .unwrap()
                .name,
            "Concurrent owner name"
        );
    }

    /// Hiding the sidebar while one of its menus has the keyboard hands the
    /// keyboard back, though the hidden sidebar no longer renders.
    #[gpui::test]
    fn test_hiding_the_sidebar_hands_its_menus_focus_back(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.sync_sidebar(cx);
        });
        let composer = chat.update(cx, |this, cx| {
            this.composer
                .clone()
                .expect("composer")
                .read(cx)
                .focus_handle(cx)
        });
        cx.update(|window, app| window.focus(&composer, app));
        press(cx, "menu-session-s1");
        assert_eq!(open_menu(&chat, cx), "Task(s1)");
        cx.simulate_keystrokes("secondary-b");
        assert_eq!(open_menu(&chat, cx), "");
        assert_eq!(cx.update(|window, app| window.focused(app)), Some(composer));
    }

    /// Escape closes whichever sidebar popup is open.
    #[gpui::test]
    fn test_escape_closes_the_sidebar_popups(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.set_header_menu_open(true, cx));
            this.escape(cx);
            assert!(!this.sidebar.read(cx).header_menu_open());
            this.sidebar
                .update(cx, |sidebar, cx| sidebar.open_task_menu_for_test("s1", cx));
            this.escape(cx);
            assert!(this.sidebar.read(cx).task_menu().is_none());
        });
    }

    #[gpui::test]
    fn test_late_send_ack_does_not_revive_a_finished_run(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Started,
                cx,
            );
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert!(this.active_runs.is_empty());
            assert!(this.finished_runs.contains(&"run-1".to_string()));
            // Bounded: old ids fall off the front.
            for ix in 0..FINISHED_RUNS_KEPT + 5 {
                this.handle_run_event(
                    "s1",
                    &format!("run-x{ix}"),
                    maple_agent::agent::AgentRunEvent::Finished(
                        maple_agent::agent::AgentRunTerminal::Completed,
                    ),
                    cx,
                );
            }
            assert_eq!(this.finished_runs.len(), FINISHED_RUNS_KEPT);
            assert!(!this.finished_runs.contains(&"run-1".to_string()));
        });
    }

    #[gpui::test]
    fn test_another_task_finishing_keeps_the_waiting_line(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.awaiting_first_token = true;
            this.handle_run_event(
                "s2",
                "run-2",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert!(this.awaiting_first_token);
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert!(!this.awaiting_first_token);
        });
    }

    #[gpui::test]
    fn test_promoted_queue_item_requests_its_attachments(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut promoted = user_item("u1", "queued text");
            promoted.input = Some(serde_json::json!({
                "attachments": [{ "id": "att-9", "name": "shot.png", "mimeType": "image/png", "size": 24, "executionPath": "/uploads/shot.png" }]
            }));
            this.handle_run_event(
                "s1",
                "run-1",
                maple_agent::agent::AgentRunEvent::QueuePromoted {
                    queue_id: "q1".to_string(),
                    snapshot: maple_agent::agent::AgentDesktopQueueSnapshot {
                        revision: 1,
                        items: Vec::new(),
                    },
                    item: promoted,
                },
                cx,
            );
            assert_eq!(this.timeline.len(), 1);
            assert!(this.attachment_requests.contains("att-9"));
        });
    }

    #[gpui::test]
    fn test_toggle_tool_finds_its_row_by_id(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.replace_timeline(vec![item("t1", "tool", None), item("t2", "tool", None)]);
            this.toggle_tool("t2", cx);
            assert!(this.toggled_tools.contains("t2"));
            // An id that left the timeline toggles nothing and does not
            // touch the list.
            this.toggle_tool("gone", cx);
            assert!(this.toggled_tools.contains("gone"));
            this.toggle_tool("t2", cx);
            assert!(!this.toggled_tools.contains("t2"));
        });
    }

    #[gpui::test]
    fn test_second_mic_click_while_opening_is_ignored(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.toggle_recording(cx);
            assert!(this.recording_starting);
            // The first start has not landed: the second click must not
            // open the microphone again or stop a recording that is not
            // there yet.
            this.toggle_recording(cx);
            assert!(this.recording_starting);
            assert!(!this.recording);
        });
    }

    #[gpui::test]
    fn test_leaving_the_selected_task_clears_its_composer_state(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.ask_side_question("s1", "why?", cx);
            this.queue_edit = Some(QueueEdit {
                queue_id: "q1".to_string(),
                draft: String::new(),
            });
            this.leave_selected_session(cx);
            assert_eq!(this.selected_session, None);
            assert!(this.btw.is_none());
            assert!(this.queue.is_empty());
            assert!(this.queue_edit.is_none());
        });
    }

    #[gpui::test]
    fn test_project_selection_clears_view_but_preserves_background_work(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.booting = false;
            this.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            this.pending_questions = vec![crate::backend::PendingQuestion {
                session_id: "s1".to_string(),
                request_id: "question-1".to_string(),
                questions: Vec::new(),
            }];
            this.queue_edit = Some(QueueEdit {
                queue_id: "q1".to_string(),
                draft: String::new(),
            });

            let left = this.clear_selected_session_presentation(cx);

            assert_eq!(left.as_deref(), Some("s1"));
            assert_eq!(this.selected_session, None);
            assert!(this.queue.is_empty());
            assert!(this.queue_edit.is_none());
            assert_eq!(
                this.active_runs.get("s1").map(String::as_str),
                Some("run-1")
            );
            assert_eq!(this.pending_questions.len(), 1);
        });
    }

    #[gpui::test]
    fn test_archive_root_during_project_selection_sets_a_notice(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.root_selecting = true;
            this.archive_root("/tmp/proj", cx);
            assert!(this.notice.is_some());
        });
    }

    #[gpui::test]
    fn test_switching_tasks_drops_item_caches(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.tool_summaries.insert("t1".to_string(), "old".into());
            this.attachment_requests.insert("att-1".to_string());
            this.toggled_tools.insert("t1".to_string());
            let stored = HashMap::from([("t9".to_string(), SharedString::from("stored"))]);
            this.set_active_session(summary("s2", "B"), Vec::new(), stored, cx);
            assert!(!this.tool_summaries.contains_key("t1"));
            assert_eq!(
                this.tool_summaries.get("t9").map(|s| s.as_ref()),
                Some("stored")
            );
            assert!(this.attachment_requests.is_empty());
            assert!(this.toggled_tools.is_empty());
            // Re-selecting the same task keeps them.
            this.toggled_tools.insert("t2".to_string());
            this.set_active_session(summary("s2", "B"), Vec::new(), HashMap::new(), cx);
            assert!(this.toggled_tools.contains("t2"));
            assert!(this.tool_summaries.contains_key("t9"));
        });
    }

    #[gpui::test]
    fn test_sidebar_rows_follow_titles_and_project_names(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "Fix Login")];
            this.sync_sidebar(cx);
            {
                let sidebar = this.sidebar.read(cx);
                assert_eq!(sidebar.rows().len(), 1);
                assert_eq!(sidebar.rows()[0].search, "fix login");
                assert_eq!(sidebar.rows()[0].project_name.as_ref(), "proj");
            }
            // The filter matches the project name case-insensitively.
            this.set_sidebar_filter(&"PROJ".to_lowercase(), cx);
            assert_eq!(this.sidebar_active(cx), vec![0]);
            this.set_sidebar_filter("", cx);
            // A rename moves the row strings.
            this.upsert_session(summary("s1", "Renamed"), cx);
            assert_eq!(this.sidebar.read(cx).rows()[0].title.as_ref(), "Renamed");
            // Search retains raw line breaks.
            for title in ["Two\nlines", "Two\r\nlines", "Two\rlines", "Two lines"] {
                this.upsert_session(summary("s1", title), cx);
                let sidebar = this.sidebar.read(cx);
                assert_eq!(sidebar.rows()[0].title.as_ref(), "Two lines");
                assert_eq!(sidebar.rows()[0].search, title.to_lowercase());
            }
            // Case-only renames still refresh the displayed title.
            this.upsert_session(summary("s1", "two lines"), cx);
            assert_eq!(this.sidebar.read(cx).rows()[0].title.as_ref(), "two lines");
            // Filtering reuses the normalized row cache.
            this.upsert_session(summary("s1", "Two\nlines"), cx);
            let built = this.sidebar.read(cx).rows()[0].title.as_ptr();
            this.set_sidebar_filter("two", cx);
            assert_eq!(this.sidebar.read(cx).rows()[0].title.as_ptr(), built);
            this.set_sidebar_filter("", cx);
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.set_project_name_for_test("/tmp/proj", "Nice");
            });
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "Nice"
            );
            this.sidebar.update(cx, |sidebar, _| {
                sidebar.set_project_name_for_test("/tmp/proj", "Nice\nname");
            });
            assert_eq!(
                this.sidebar.read(cx).rows()[0].project_name.as_ref(),
                "Nice name"
            );
        });
    }

    /// Task stepping walks the sidebar rows across projects and stops at both ends.
    #[gpui::test]
    fn test_task_stepping_walks_the_whole_list(cx: &mut TestAppContext) {
        let local = |id: &str| Navigate {
            computer: None,
            destination: Destination::Task(id.into()),
        };
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let mut other = summary("s3", "C");
            other.project_root = "/work/beta".to_string();
            this.sessions = vec![summary("s1", "A"), summary("s2", "B"), other];
            this.project_root = Some("/tmp/proj".to_string());
            this.sync_sidebar(cx);
            // The screen fixture selects s1: one step moves to s2, and
            // back stops at the top.
            assert_eq!(
                this.task_step_target(1, cx).map(|(_, request)| request),
                Some(local("s2"))
            );
            assert_eq!(
                this.task_step_target(-1, cx),
                None,
                "the first task is the top"
            );
            this.selected_session = Some("s2".to_string());
            this.sync_sidebar_selection(cx);
            assert_eq!(
                this.task_step_target(1, cx).map(|(_, request)| request),
                Some(local("s3"))
            );
            assert_eq!(
                this.task_step_target(-1, cx).map(|(_, request)| request),
                Some(local("s1"))
            );
            // With nothing selected, each direction enters from its end.
            this.selected_session = None;
            this.sync_sidebar_selection(cx);
            assert_eq!(
                this.task_step_target(1, cx).map(|(_, request)| request),
                Some(local("s1"))
            );
            assert_eq!(
                this.task_step_target(-1, cx).map(|(_, request)| request),
                Some(local("s3"))
            );
        });
    }

    #[gpui::test]
    fn test_cross_project_task_selection_preserves_all_active_runs(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/alpha".to_string());
            this.sessions = vec![
                summary_at("s1", "A", "/work/alpha"),
                summary_at("s2", "B", "/work/beta"),
            ];
            this.selected_session = Some("s1".to_string());
            this.active_runs = HashMap::from([
                ("s1".to_string(), "run-a".to_string()),
                ("s2".to_string(), "run-b".to_string()),
            ]);
            this.tool_summaries.insert("old".to_string(), "old".into());
            this.attachment_requests.insert("old".to_string());

            this.set_active_session(
                summary_at("s2", "B", "/work/beta"),
                Vec::new(),
                HashMap::new(),
                cx,
            );

            assert_eq!(this.selected_session.as_deref(), Some("s2"));
            assert_eq!(this.project_root.as_deref(), Some("/work/beta"));
            assert_eq!(this.active_runs.len(), 2);
            assert_eq!(
                this.active_runs.get("s1").map(String::as_str),
                Some("run-a")
            );
            assert_eq!(
                this.active_runs.get("s2").map(String::as_str),
                Some("run-b")
            );
            assert!(this.tool_summaries.is_empty());
            assert!(this.attachment_requests.is_empty());
            assert!(!this.root_selecting);
        });
    }

    #[gpui::test]
    fn test_new_task_request_always_names_the_visible_project(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            assert!(this.new_session_request().is_none());
            this.project_root = Some("/work/beta".to_string());
            let request = this.new_session_request().expect("explicit root request");
            assert_eq!(request.project_root.as_deref(), Some("/work/beta"));
        });
    }

    #[gpui::test]
    fn test_stale_new_task_completion_keeps_its_row_without_stealing_selection(
        cx: &mut TestAppContext,
    ) {
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.project_root = Some("/work/beta".to_string());
            this.selected_session = Some("newer".to_string());
            this.selection_generation = 2;
            this.session_setup_pending = true;
            this.pending_first_send = Some(FirstSend::Message {
                text: "hello".to_string(),
                steer: false,
            });

            this.finish_new_session(summary_at("created", "Created", "/work/alpha"), 1, cx);

            assert!(!this.session_setup_pending);
            assert_eq!(this.selected_session.as_deref(), Some("newer"));
            assert_eq!(this.project_root.as_deref(), Some("/work/beta"));
            assert!(this.sessions.iter().any(|session| session.id == "created"));
            // The message it was created for is not sent into a task the
            // user left; it is reported instead.
            assert!(this.pending_first_send.is_none());
            assert!(!this.awaiting_first_token);
            assert!(this.notice.is_some());
        });
    }

    #[gpui::test]
    fn test_running_and_completed_unread_are_session_scoped(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![
                summary_at("s1", "A", "/work/alpha"),
                summary_at("s2", "B", "/work/beta"),
            ];
            this.selected_session = Some("s1".to_string());

            this.handle_run_event("s1", "run-a", AgentRunEvent::Started, cx);
            this.handle_run_event("s2", "run-b", AgentRunEvent::Started, cx);
            assert_eq!(this.session_activity("s1"), Some(SessionActivity::Running));
            assert_eq!(this.session_activity("s2"), Some(SessionActivity::Running));

            this.handle_run_event(
                "s2",
                "run-b",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );
            assert_eq!(this.session_activity("s1"), Some(SessionActivity::Running));
            assert_eq!(
                this.session_activity("s2"),
                Some(SessionActivity::CompletedUnread)
            );

            // The marker survives the click; the snapshot landing reads it.
            this.select_session("s2", cx);
            assert_eq!(
                this.session_activity("s2"),
                Some(SessionActivity::CompletedUnread)
            );
            this.set_active_session(
                summary_at("s2", "B", "/work/beta"),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            assert_eq!(this.session_activity("s2"), None);
            assert_eq!(this.session_activity("s1"), Some(SessionActivity::Running));
        });
    }

    /// A queued turn that starts after a completion and then fails must
    /// not leave the earlier completion's marker behind: the failure's
    /// marker replaces it.
    #[gpui::test]
    fn test_later_failed_run_clears_an_earlier_unread_completion(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.handle_run_event("s2", "run-1", AgentRunEvent::Started, cx);
            this.handle_run_event(
                "s2",
                "run-1",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );
            this.handle_run_event("s2", "run-2", AgentRunEvent::Started, cx);
            assert_eq!(this.session_activity("s2"), Some(SessionActivity::Running));
            this.handle_run_event(
                "s2",
                "run-2",
                AgentRunEvent::Finished(AgentRunTerminal::Failed),
                cx,
            );
            assert_eq!(this.session_activity("s2"), Some(SessionActivity::Failed));
            assert!(this.completed_unread_sessions.is_empty());
        });
    }

    /// A failure off screen marks the task until it is opened; a stop
    /// marks nothing, and neither counts as an unread completion.
    #[gpui::test]
    fn test_only_successful_background_completion_becomes_unread(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.selected_session = Some("shown".to_string());
            for (session, run, terminal) in [
                ("failed", "run-failed", AgentRunTerminal::Failed),
                ("cancelled", "run-cancelled", AgentRunTerminal::Cancelled),
            ] {
                this.handle_run_event(session, run, AgentRunEvent::Started, cx);
                this.handle_run_event(session, run, AgentRunEvent::Finished(terminal), cx);
            }
            this.handle_run_event("shown", "run-shown", AgentRunEvent::Started, cx);
            this.handle_run_event(
                "shown",
                "run-shown",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );

            assert!(this.completed_unread_sessions.is_empty());
            assert_eq!(
                this.session_activity("failed"),
                Some(SessionActivity::Failed)
            );
            assert_eq!(this.session_activity("cancelled"), None);
        });
    }

    /// A failure on the open task is in front of the user: no marker.
    /// Opening a task that failed off screen clears its marker.
    #[gpui::test]
    fn test_failed_marker_clears_when_the_task_is_opened(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![
                summary_at("s1", "A", "/work/alpha"),
                summary_at("s2", "B", "/work/beta"),
            ];
            this.selected_session = Some("s1".to_string());
            for session in ["s1", "s2"] {
                this.handle_run_event(session, "run", AgentRunEvent::Started, cx);
                this.handle_run_event(
                    session,
                    "run",
                    AgentRunEvent::Finished(AgentRunTerminal::Failed),
                    cx,
                );
            }
            assert_eq!(this.session_activity("s1"), None);
            assert_eq!(this.session_activity("s2"), Some(SessionActivity::Failed));
            assert_eq!(
                this.sidebar.read(cx).session_activity("s2"),
                Some(SessionActivity::Failed)
            );

            this.set_active_session(
                summary_at("s2", "B", "/work/beta"),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            assert_eq!(this.session_activity("s2"), None);
            assert_eq!(this.sidebar.read(cx).session_activity("s2"), None);
        });
    }

    /// A question puts its task's row in the needs-you state ahead of the
    /// run it paused, here and in the snapshot other computers show;
    /// resolving it, or the run ending, clears that.
    #[gpui::test]
    fn test_waiting_question_marks_its_task_until_resolved(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.sessions = vec![summary("s1", "One")];
            this.selected_session = Some("other".to_string());
            this.handle_run_event("s1", "run", AgentRunEvent::Started, cx);
            this.apply_service_event(one_question("q1", "Which file?"), cx);
            assert_eq!(this.session_activity("s1"), Some(SessionActivity::NeedsYou));
            assert_eq!(
                this.sidebar.read(cx).session_activity("s1"),
                Some(SessionActivity::NeedsYou)
            );
            assert_eq!(
                this.computer_snapshot("This computer".into(), cx)
                    .activity
                    .of("s1"),
                Some(SessionActivity::NeedsYou)
            );

            this.apply_service_event(
                AgentServiceEvent::QuestionResolved {
                    request_id: "req-q1".to_string(),
                },
                cx,
            );
            assert_eq!(
                this.sidebar.read(cx).session_activity("s1"),
                Some(SessionActivity::Running)
            );

            this.apply_service_event(one_question("q2", "Which branch?"), cx);
            this.handle_run_event(
                "s1",
                "run",
                AgentRunEvent::Finished(AgentRunTerminal::Cancelled),
                cx,
            );
            assert_eq!(this.sidebar.read(cx).session_activity("s1"), None);
        });
    }

    #[gpui::test]
    fn test_terminal_run_cannot_be_resurrected_by_an_older_status(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal, AgentRuntimeStatus};

        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.handle_run_event("s2", "run-2", AgentRunEvent::Started, cx);
            this.handle_run_event(
                "s2",
                "run-2",
                AgentRunEvent::Finished(AgentRunTerminal::Completed),
                cx,
            );
            assert!(!this.active_runs.contains_key("s2"));

            this.apply_service_event(
                AgentServiceEvent::RuntimeStatus(AgentRuntimeStatus {
                    running: true,
                    project_root: Some("/work/alpha".to_string()),
                    model: None,
                    active_runs: HashMap::from([("s2".to_string(), "run-2".to_string())]),
                }),
                cx,
            );

            assert!(!this.active_runs.contains_key("s2"));
            assert_eq!(
                this.session_activity("s2"),
                Some(SessionActivity::CompletedUnread)
            );
        });
    }

    #[gpui::test]
    fn test_finished_only_clears_its_own_run(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            this.active_runs
                .insert("s1".to_string(), "run-old".to_string());
            this.active_runs
                .insert("s1".to_string(), "run-new".to_string());
            this.handle_run_event(
                "s1",
                "run-old",
                maple_agent::agent::AgentRunEvent::Finished(
                    maple_agent::agent::AgentRunTerminal::Completed,
                ),
                cx,
            );
            assert_eq!(
                this.active_runs.get("s1").map(String::as_str),
                Some("run-new")
            );
            assert!(!this.completed_unread_sessions.contains("s1"));
        });
    }

    fn png_bytes() -> Vec<u8> {
        // Only the signature matters: the draft checks the magic bytes.
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0; 16]);
        bytes
    }

    fn sized_image(width: u32, height: u32) -> Arc<gpui::Image> {
        // Rendering regressions need decodable pixels: the signature-only
        // draft fixture never gives gpui an intrinsic image size.
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(width, height)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .expect("encode fixture image");
        Arc::new(gpui::Image::from_bytes(
            gpui::ImageFormat::Png,
            bytes.into_inner(),
        ))
    }

    /// A message with one picture whose file is stored and whose send has
    /// gone out: the state between the upload finishing and the reply that
    /// names the run.
    fn picture_send_awaiting_reply(
        chat: &ChatScreen,
        text: &str,
        picture: Arc<gpui::Image>,
        stored: &str,
    ) -> sending::SendPreview {
        let mut draft = DraftAttachment::for_test(1, "shot.png", true);
        draft.mime_type = "image/png".into();
        draft.picture = Some(picture);
        let drafts = vec![draft];
        let mut preview = sending::SendPreview::new(Some("s1".into()), text, &drafts)
            .capture_timeline(&chat.timeline)
            .uploading();
        preview.prepare(uploads::PreparedSend {
            request: AgentSendMessageRequest {
                session_id: "s1".into(),
                text: text.into(),
                model: None,
                context_limit: None,
                vision_capable: true,
                steer: false,
                queue_id: None,
                attachments: vec![stored.into()],
            },
            send: UnresolvedSend {
                backend: chat.backend.clone(),
                outcome: None,
                session: "s1".into(),
                text: text.into(),
                attachments: drafts,
                from_composer: true,
            },
            fence: uploads::UploadFence::default(),
        });
        // Dispatch takes the prepared send with it.
        assert!(preview.take_prepared().is_some());
        preview
    }

    fn image_message(id: &str, text: &str, attachments: &[&str]) -> AgentTimelineItem {
        let mut message = user_item(id, text);
        message.input = Some(serde_json::json!({
            "attachments": attachments.iter().map(|id| serde_json::json!({
                "id": id,
                "name": format!("{id}.png"),
                "mimeType": "image/png",
                "size": 1024,
                "executionPath": format!("/uploads/{id}.png"),
            })).collect::<Vec<_>>()
        }));
        message
    }

    #[gpui::test]
    fn message_images_stay_thumbnail_sized_above_the_text(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let landscape = sized_image(2000, 300);
        let portrait = sized_image(300, 2000);
        let (_chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![
                image_message(
                    "screenshots",
                    "Please check these screenshots.",
                    &["wide", "tall"],
                ),
                image_message("image-only", "", &["only"]),
            ]);
            this.attachment_images
                .insert("wide".into(), landscape.clone());
            this.attachment_images
                .insert("tall".into(), portrait.clone());
            this.attachment_images.insert("only".into(), landscape);
        });

        for width in [1200., 480.] {
            cx.simulate_resize(gpui::size(px(width), px(800.)));
            cx.run_until_parked();
            let row = cx
                .debug_bounds("timeline-row-screenshots")
                .expect("message row");
            let bubble = cx
                .debug_bounds("message-bubble-screenshots")
                .expect("message text");
            for selector in ["attachment-thumbnail-wide", "attachment-thumbnail-tall"] {
                let thumbnail = cx.debug_bounds(selector).expect("image thumbnail");
                assert_eq!(thumbnail.size, gpui::size(px(72.), px(72.)));
                assert!(thumbnail.left() >= row.left(), "{selector} left the row");
                assert!(thumbnail.right() <= row.right(), "{selector} left the row");
                assert!(
                    thumbnail.bottom() <= bubble.top(),
                    "images belong above the text"
                );
            }
            let image_only_row = cx
                .debug_bounds("timeline-row-image-only")
                .expect("image-only message");
            let image_only = cx
                .debug_bounds("attachment-thumbnail-only")
                .expect("image-only thumbnail");
            assert_eq!(image_only.size, gpui::size(px(72.), px(72.)));
            assert!(image_only.left() >= image_only_row.left());
            assert!(image_only.right() <= image_only_row.right());
            assert!(
                cx.debug_bounds("message-bubble-image-only").is_none(),
                "an image-only message has no empty text bubble"
            );
        }
    }

    fn reply_with_pictures(id: &str, text: &str, pictures: &[(&str, &str)]) -> AgentTimelineItem {
        let mut reply = item(id, "message", Some(text));
        reply.input = Some(serde_json::json!({
            maple_agent::store::MARKDOWN_IMAGES_KEY: pictures.iter().map(|(source, id)| {
                serde_json::json!({
                    "source": source,
                    "id": id,
                    "name": "picture.png",
                    "mimeType": "image/png",
                    "size": 1024,
                })
            }).collect::<Vec<_>>()
        }));
        reply
    }

    #[gpui::test]
    fn reply_pictures_keep_their_shape_at_every_width(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let wide = sized_image(1200, 600);
        let tall = sized_image(400, 1600);
        let small = sized_image(64, 32);
        let (chat, cx) = chat_window(cx, move |this, cx| {
            this.sidebar_collapsed = true;
            this.selected_session = Some("s1".into());
            this.replace_timeline(vec![
                reply_with_pictures(
                    "pictures",
                    "Before\n\n![The wide chart](out/wide.png)\n\n![tall](tall.png)\n\n\
                     ![small](small.png)\n\n![not copied](missing.png)\n\n\
                     | ![in a table](out/wide.png) |\n|---|",
                    &[
                        ("out/wide.png", "wide"),
                        ("tall.png", "tall"),
                        ("small.png", "small"),
                    ],
                ),
                item("no-list", "message", Some("![No list](out/wide.png)")),
            ]);
            this.attachment_viewport = 0..this.timeline.len();
            for (id, picture, size) in [
                ("wide", wide, (1200, 600)),
                ("tall", tall, (400, 1600)),
                ("small", small, (64, 32)),
            ] {
                this.insert_picture(
                    id,
                    picture,
                    crate::ui::chat::attachments::PictureShape {
                        size: Some(size),
                        animation_pixels: 0,
                    },
                    cx,
                );
            }
        });
        let ratio = |bounds: gpui::Bounds<gpui::Pixels>| {
            f32::from(bounds.size.width) / f32::from(bounds.size.height)
        };
        for width in [1200., 520.] {
            cx.simulate_resize(gpui::size(px(width), px(900.)));
            cx.run_until_parked();
            let row = cx.debug_bounds("timeline-row-pictures").expect("reply row");
            let picture = cx
                .debug_bounds("markdown-image-wide")
                .expect("a listed picture draws");
            assert!(picture.size.width <= px(720.), "{picture:?}");
            assert!(picture.right() <= row.right(), "{picture:?} left {row:?}");
            assert!((ratio(picture) - 2.).abs() < 0.02, "{picture:?}");
            let tall = cx.debug_bounds("markdown-image-tall").expect("portrait");
            assert!(tall.size.height <= px(480.5), "{tall:?}");
            assert!((ratio(tall) - 0.25).abs() < 0.02, "{tall:?}");
            let small = cx.debug_bounds("markdown-image-small").expect("small");
            assert!(small.size.width <= px(64.5), "never enlarged: {small:?}");
        }
        cx.simulate_resize(gpui::size(px(1200.), px(900.)));
        cx.run_until_parked();
        let tall = cx.debug_bounds("markdown-image-tall").expect("portrait");
        assert!((tall.size.height - px(480.)).abs() < px(0.5), "{tall:?}");
        // The table's image and a row without a list keep their text.
        chat.update(cx, |this, _| {
            assert_eq!(
                this.timeline
                    .iter()
                    .flat_map(crate::ui::chat::transcript::picture_ids)
                    .count(),
                3
            );
        });
    }

    #[gpui::test]
    fn a_streamed_reply_takes_the_picture_list_of_its_saved_row(cx: &mut TestAppContext) {
        use crate::ui::chat::paging::wants_reply_pictures;
        use maple_agent::agent::{AgentLiveRowIdentity, AgentPersistedRowIdentity};
        cx.update(|cx| cx.set_reduce_motion(true));
        let mut streamed = item("streamed", "message", Some("Done:\n\n![shot](shot.png)"));
        streamed.live = Some(AgentLiveRowIdentity {
            run_id: "run".into(),
            occurrence: 1,
        });
        assert!(!wants_reply_pictures(&streamed), "not saved yet");
        streamed.persisted = Some(AgentPersistedRowIdentity {
            task_id: "s1".into(),
            rows_epoch: 1,
            row_seq: 2,
            update_seq: 2,
        });
        assert!(wants_reply_pictures(&streamed));
        let mut from_history = streamed.clone();
        from_history.live = None;
        assert!(
            !wants_reply_pictures(&from_history),
            "pages carry their list"
        );
        let mut no_picture = streamed.clone();
        no_picture.text = Some("Done.".into());
        assert!(!wants_reply_pictures(&no_picture));
        let mut from_user = streamed.clone();
        from_user.role = Some("user".into());
        assert!(!wants_reply_pictures(&from_user));

        let saved = reply_with_pictures("saved", "", &[("shot.png", "shot")])
            .input
            .unwrap();
        let (chat, cx) = chat_window(cx, move |this, cx| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![streamed]);
            this.attachment_viewport = 0..1;
            this.insert_picture(
                "shot",
                sized_image(800, 400),
                crate::ui::chat::attachments::PictureShape {
                    size: Some((800, 400)),
                    animation_pixels: 0,
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("markdown-image-shot").is_none(),
            "without its list the reply shows the text"
        );
        chat.update(cx, |this, cx| {
            // Rows are keyed by their view identity, not the item id.
            let key = this.timeline[0].id.clone();
            // Another task's row never takes the list.
            this.apply_reply_pictures(&key, "s2", saved.clone(), cx);
            assert!(this.timeline[0].input.is_none());
            this.apply_reply_pictures(&key, "s1", saved, cx);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("markdown-image-shot").is_some());
    }

    #[gpui::test]
    fn dropped_pictures_are_released_on_the_next_render(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![reply_with_pictures(
                "pictures",
                "![a](a.png)",
                &[("a.png", "a")],
            )]);
            this.attachment_viewport = 0..1;
            this.insert_attachment_image("a", sized_image(40, 20), cx);
        });
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            // A newer copy replaces the cached one; the old one is released.
            this.insert_attachment_image("a", sized_image(40, 20), cx);
            assert_eq!(this.released_pictures.len(), 1);
            this.release_all_pictures();
            assert_eq!(this.released_pictures.len(), 2);
            assert!(this.attachment_images.is_empty());
            cx.notify();
        });
        cx.run_until_parked();
        chat.update(cx, |this, _| assert!(this.released_pictures.is_empty()));
    }

    #[gpui::test]
    fn a_picture_in_the_preview_is_released_once_the_preview_closes(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![reply_with_pictures(
                "pictures",
                "![a](a.png)",
                &[("a.png", "a")],
            )]);
            this.attachment_viewport = 0..1;
            this.insert_attachment_image("a", sized_image(40, 20), cx);
        });
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            let shown = this.attachment_images["a"].clone();
            assert!(
                this.drawn_pictures
                    .borrow()
                    .contains(&(Arc::as_ptr(&shown) as usize)),
                "the reply drew it"
            );
            this.open_lightbox(shown, cx);
            this.release_all_pictures();
            cx.notify();
        });
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            assert_eq!(this.released_pictures.len(), 1, "kept while shown");
            this.close_lightbox(cx);
        });
        cx.run_until_parked();
        chat.update(cx, |this, _| {
            assert!(this.released_pictures.is_empty());
            assert!(this.drawn_pictures.borrow().is_empty());
        });
    }

    #[gpui::test]
    fn a_file_link_acts_only_for_the_task_on_screen_and_one_at_a_time(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, _| {
            this.selected_session = Some("s1".into());
        });
        chat.update(cx, |this, cx| {
            let generation = this.pages.generation;
            this.notice = None;
            // A click bound to another task, or to an older page of this
            // one, does nothing.
            this.open_task_link("s2", generation, "out/report.pdf".into(), cx);
            this.open_task_link(
                "s1",
                generation.wrapping_add(1),
                "out/report.pdf".into(),
                cx,
            );
            assert!(!this.file_link_pending);
            assert!(this.notice.is_none());
            // A second file waits for the first.
            this.file_link_pending = true;
            this.open_task_link("s1", generation, "out/report.pdf".into(), cx);
            assert_eq!(
                this.notice,
                Some(crate::ui::i18n::UiText::key("chat-file-busy"))
            );
        });
    }

    #[gpui::test]
    fn message_thumbnail_opens_a_fitted_image_and_dismisses_without_clicking_through(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let landscape = sized_image(2000, 300);
        let portrait = sized_image(300, 2000);
        let (chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![image_message(
                "screenshots",
                "Images",
                &["wide", "tall"],
            )]);
            this.attachment_images
                .insert("wide".into(), landscape.clone());
            this.attachment_images
                .insert("tall".into(), portrait.clone());
        });

        for (width, height) in [(1200., 800.), (480., 440.)] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.run_until_parked();
            for (selector, expected_image, shape) in [
                ("attachment-thumbnail-wide", &landscape, 2000. / 300.),
                ("attachment-thumbnail-tall", &portrait, 300. / 2000.),
            ] {
                press(cx, selector);
                cx.run_until_parked();
                chat.read_with(cx, |this, _| {
                    assert!(Arc::ptr_eq(
                        this.lightbox.as_ref().expect("opened image"),
                        expected_image
                    ));
                });
                // The picture is as large as the window allows, whole and
                // in its own shape; the card is no larger than the picture.
                let image = cx.debug_bounds("lightbox-image").expect("expanded image");
                let (room_width, room_height) = (width * 0.9, height * 0.9);
                let (image_width, image_height) =
                    (image.size.width.as_f32(), image.size.height.as_f32());
                assert!(image_width <= room_width + 1. && image_height <= room_height + 1.);
                assert!(
                    (image_width - room_width).abs() < 1.
                        || (image_height - room_height).abs() < 1.,
                    "the picture fills the room in one direction: {image:?}"
                );
                assert!(
                    (image_width / image_height / shape - 1.).abs() < 0.02,
                    "the card keeps the picture's shape: {image:?}"
                );
                assert!(image.left() >= px(0.) && image.right() <= px(width));
                assert!(image.top() >= px(0.) && image.bottom() <= px(height));

                cx.simulate_click(image.center(), gpui::Modifiers::default());
                cx.run_until_parked();
                assert!(
                    chat.read_with(cx, |this, _| this.lightbox.is_some()),
                    "clicking the image keeps it open"
                );
                // Beside the picture, well inside the window: the dimmed
                // backdrop, wherever it shows, closes the preview.
                let beside = if shape > 1. {
                    gpui::point(image.center().x, image.top() - px(12.))
                } else {
                    gpui::point(image.left() - px(12.), image.center().y)
                };
                cx.simulate_click(beside, gpui::Modifiers::default());
                cx.run_until_parked();
                assert!(
                    chat.read_with(cx, |this, _| this.lightbox.is_none()),
                    "clicking beside the picture closes it"
                );

                press(cx, selector);
                cx.run_until_parked();
                cx.simulate_click(gpui::point(px(2.), px(2.)), gpui::Modifiers::default());
                cx.run_until_parked();
                assert!(
                    chat.read_with(cx, |this, _| this.lightbox.is_none()),
                    "clicking the scrim closes the image"
                );

                press(cx, selector);
                press(cx, "lightbox-close");
                cx.run_until_parked();
                assert!(chat.read_with(cx, |this, _| this.lightbox.is_none()));
            }
        }
    }

    /// The message being sent draws its attachments as the sent message
    /// does: the same thumbnail above the same bubble. When the host's row
    /// takes over, nothing changes shape or place within the message, and
    /// the row shows the picture at once though its stored copy has not
    /// loaded.
    #[gpui::test]
    fn a_sent_picture_keeps_its_place_when_its_row_takes_over(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let picture = sized_image(144, 81);
        let (chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![user_item("earlier", "An earlier message")]);
            // The stored pictures are being read and do not arrive here; a
            // read that fails would rightly show the file as unavailable.
            this.attachment_requests
                .extend(["shot".to_string(), "only".to_string()]);
        });
        let send = |text: &'static str, send_id: &'static str, stored: &'static str| {
            let picture = picture.clone();
            move |this: &mut ChatScreen, cx: &mut Context<ChatScreen>| {
                let preview = picture_send_awaiting_reply(this, text, picture, stored);
                this.sending_previews.insert(send_id.into(), preview);
                cx.notify();
            }
        };
        let arrive = |id: &'static str, text: &'static str, attachment: &'static str| {
            move |this: &mut ChatScreen, cx: &mut Context<ChatScreen>| {
                this.handle_service_event(
                    AgentServiceEvent::TimelineItem {
                        session_id: "s1".into(),
                        run_id: Some(format!("run-{id}")),
                        item: image_message(id, text, &[attachment]),
                    },
                    cx,
                );
                assert!(
                    this.attachment_images.is_empty(),
                    "the stored picture has not loaded"
                );
            }
        };
        let thumbnail = gpui::size(px(72.), px(72.));

        chat.update(cx, send("Look at this", "send-1", "shot"));
        cx.run_until_parked();
        let sending_picture = cx
            .debug_bounds("pending-send-thumbnail-0")
            .expect("the picture while sending");
        let sending_text = cx
            .debug_bounds("pending-send-body")
            .expect("the text while sending");
        assert_eq!(sending_picture.size, thumbnail);
        assert!(
            sending_picture.bottom() <= sending_text.top(),
            "the picture sits above the text, outside its bubble"
        );

        chat.update(cx, arrive("first", "Look at this", "shot"));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("pending-send-body").is_none(),
            "the row took over"
        );
        let sent_picture = cx
            .debug_bounds("attachment-thumbnail-shot")
            .expect("the row shows the picture at once");
        let sent_text = cx
            .debug_bounds("message-bubble-first")
            .expect("the sent text");
        assert_eq!(sent_picture.size, sending_picture.size);
        assert_eq!(sent_text.size, sending_text.size);
        assert_eq!(sent_picture.left(), sending_picture.left());
        assert_eq!(sent_text.left(), sending_text.left());
        assert_eq!(
            sent_text.top() - sent_picture.bottom(),
            sending_text.top() - sending_picture.bottom(),
            "the picture and the text keep their distance"
        );

        // A message of pictures only: no bubble, before or after.
        chat.update(cx, send("", "send-2", "only"));
        cx.run_until_parked();
        let sending_picture = cx
            .debug_bounds("pending-send-thumbnail-0")
            .expect("the picture while sending");
        assert_eq!(sending_picture.size, thumbnail);
        assert!(
            cx.debug_bounds("pending-send-body").is_none(),
            "no empty bubble while sending"
        );
        chat.update(cx, arrive("second", "", "only"));
        cx.run_until_parked();
        let sent_picture = cx
            .debug_bounds("attachment-thumbnail-only")
            .expect("the row shows the picture at once");
        assert_eq!(sent_picture.size, sending_picture.size);
        assert_eq!(sent_picture.left(), sending_picture.left());
        assert!(cx.debug_bounds("message-bubble-second").is_none());

        // The stored picture replaces the stand-in when it loads, and the
        // stand-in goes to the release queue. (This draft's pictures are
        // one picture, which "shot" still draws.)
        let stored = sized_image(1600, 900);
        chat.update(cx, |this, cx| {
            let stand_in = this.attachment_previews["only"].clone();
            this.insert_attachment_image("only", stored.clone(), cx);
            assert!(!this.attachment_previews.contains_key("only"));
            assert!(Arc::ptr_eq(&this.attachment_images["only"], &stored));
            assert!(
                this.released_pictures
                    .iter()
                    .any(|picture| Arc::ptr_eq(picture, &stand_in))
            );
        });
        cx.run_until_parked();
        chat.update(cx, |this, _| assert!(this.released_pictures.is_empty()));
    }

    /// With motion on, the frame on which the row takes over draws its
    /// picture and its text where the message being sent had them. From
    /// there the row only eases to its own place.
    #[gpui::test]
    fn a_sent_picture_does_not_jump_on_the_frame_its_row_takes_over(cx: &mut TestAppContext) {
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| cx.set_reduce_motion(false));
        let picture = sized_image(144, 81);
        let (chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![user_item("earlier", "An earlier message")]);
            this.attachment_requests.insert("shot".to_string());
        });
        let frame_at = |at: std::time::Instant, cx: &mut gpui::VisualTestContext| {
            motion::set_test_now(Some(at));
            cx.update(|window, app| window.simulate_next_frame(app));
            cx.run_until_parked();
        };
        chat.update(cx, |this, cx| {
            let preview =
                picture_send_awaiting_reply(this, "Look at this", picture.clone(), "shot");
            this.sending_previews.insert("send-1".into(), preview);
            cx.notify();
        });
        cx.run_until_parked();
        // The message being sent has risen in and its slot has opened.
        let settled = start + motion::PANEL.settle * 4;
        frame_at(settled, cx);
        frame_at(settled, cx);
        let sending_picture = cx
            .debug_bounds("pending-send-thumbnail-0")
            .expect("the picture while sending");
        let sending_text = cx
            .debug_bounds("pending-send-body")
            .expect("the text while sending");

        chat.update(cx, |this, cx| {
            this.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: Some("run-1".into()),
                    item: image_message("sent", "Look at this", &["shot"]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        let sent_picture = cx
            .debug_bounds("attachment-thumbnail-shot")
            .expect("the row shows the picture at once");
        let sent_text = cx
            .debug_bounds("message-bubble-sent")
            .expect("the sent text");
        assert_eq!(sent_picture.size, sending_picture.size);
        assert_eq!(sent_text.size, sending_text.size);
        assert_eq!(sent_picture.left(), sending_picture.left());
        assert_eq!(sent_text.left(), sending_text.left());
        assert!(
            (sent_picture.top() - sending_picture.top()).abs() <= px(1.),
            "the picture holds still on the hand-off frame: {sending_picture:?} then {sent_picture:?}"
        );
        assert!(
            (sent_text.top() - sending_text.top()).abs() <= px(1.),
            "the text holds still on the hand-off frame: {sending_text:?} then {sent_text:?}"
        );
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn another_controllers_message_never_shows_this_drafts_picture(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let picture = sized_image(144, 81);
        let (chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.replace_timeline(vec![user_item("earlier", "An earlier message")]);
            // Neither stored picture arrives here.
            this.attachment_requests
                .extend(["theirs".to_string(), "shot".to_string()]);
        });
        chat.update(cx, |this, cx| {
            let preview =
                picture_send_awaiting_reply(this, "Look at this", picture.clone(), "shot");
            this.sending_previews.insert("send-1".into(), preview);
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("pending-send-thumbnail-0").is_some());

        // Before this send is acknowledged, a message from another controller
        // lands in the same task, also with one picture.
        let arrive = |id: &'static str, run: &'static str, attachment: &'static str| {
            move |this: &mut ChatScreen, cx: &mut Context<ChatScreen>| {
                this.handle_service_event(
                    AgentServiceEvent::TimelineItem {
                        session_id: "s1".into(),
                        run_id: Some(run.into()),
                        item: image_message(id, "A message with a picture", &[attachment]),
                    },
                    cx,
                );
            }
        };
        chat.update(cx, arrive("their-row", "run-theirs", "theirs"));
        chat.read_with(cx, |this, _| {
            assert!(
                this.attachment_previews.is_empty(),
                "their file is not one this send stored"
            );
        });
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("attachment-thumbnail-theirs").is_none(),
            "their row waits for its own picture"
        );

        // This send's own row still shows its picture from the first frame.
        chat.update(cx, arrive("our-row", "run-ours", "shot"));
        chat.read_with(cx, |this, _| {
            assert_eq!(
                this.attachment_previews.keys().collect::<Vec<_>>(),
                [&"shot".to_string()]
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("attachment-thumbnail-shot").is_some());
        assert!(cx.debug_bounds("attachment-thumbnail-theirs").is_none());
    }

    #[gpui::test]
    fn a_draft_whose_files_are_not_stored_yet_lends_no_picture(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let picture = sized_image(144, 81);
        let (chat, cx) = chat_window(cx, |this, _| {
            this.sidebar_collapsed = true;
            this.attachment_requests.insert("theirs".to_string());
        });
        chat.update(cx, |this, cx| {
            let mut draft = DraftAttachment::for_test(1, "shot.png", true);
            draft.mime_type = "image/png".into();
            draft.picture = Some(picture.clone());
            // Still uploading: no stored id to match a row against.
            let preview = sending::SendPreview::new(Some("s1".into()), "Look at this", &[draft])
                .capture_timeline(&this.timeline)
                .uploading();
            this.sending_previews.insert("send-1".into(), preview);
            this.handle_service_event(
                AgentServiceEvent::TimelineItem {
                    session_id: "s1".into(),
                    run_id: Some("run-theirs".into()),
                    item: image_message("their-row", "A message with a picture", &["theirs"]),
                },
                cx,
            );
            assert!(this.attachment_previews.is_empty());
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("attachment-thumbnail-theirs").is_none());
    }

    #[gpui::test]
    fn lightbox_owns_keyboard_input_and_restores_its_opener(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, cx| {
            this.set_application_vim_enabled(false, cx);
            this.composer_vim_enabled = false;
            this.replace_timeline(vec![image_message("screenshot", "Screenshot", &["shot"])]);
            this.attachment_images
                .insert("shot".into(), sized_image(300, 2000));
            this.composer.as_ref().unwrap().update(cx, |input, cx| {
                input.set_vim_enabled(false, cx);
                input.set_text("Unsent draft", cx);
            });
        });
        press(cx, "attachment-thumbnail-shot");
        cx.run_until_parked();
        let opener = chat.read_with(cx, |this, _| {
            this.lightbox_previous_focus
                .clone()
                .expect("focused thumbnail opener")
        });
        assert_ne!(
            cx.update(|window, app| window.focused(app)),
            Some(opener.clone())
        );
        cx.simulate_keystrokes("i j k l enter");
        cx.run_until_parked();
        chat.read_with(cx, |this, app| {
            assert!(this.lightbox.is_some());
            assert_eq!(
                this.composer.as_ref().unwrap().read(app).text(),
                "Unsent draft"
            );
            assert!(this.sending_previews.is_empty());
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(chat.read_with(cx, |this, _| this.lightbox.is_none()));
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(opener.clone())
        );
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        let after_tab = cx.update(|window, app| window.focused(app));
        assert!(
            after_tab.is_some(),
            "Tab reaches a live control after dismissal"
        );
        assert_ne!(after_tab, Some(opener));
    }

    #[gpui::test]
    fn image_thumbnails_support_keyboard_activation_and_modal_tab_navigation(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_reduce_motion(true));
        for application_vim in [false, true] {
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.set_application_vim_enabled(application_vim, cx);
                this.replace_timeline(vec![image_message("screenshot", "Screenshot", &["shot"])]);
                this.attachment_images
                    .insert("shot".into(), sized_image(300, 2000));
            });
            // Pointer activation gives the thumbnail its own focus handle. Closing
            // restores that handle, so these keys exercise the real opener rather
            // than directly calling open_lightbox or dispatching its action.
            press(cx, "attachment-thumbnail-shot");
            cx.run_until_parked();
            let opener = chat.read_with(cx, |this, _| {
                this.lightbox_previous_focus
                    .clone()
                    .expect("focused thumbnail opener")
            });
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert_eq!(
                cx.update(|window, app| window.focused(app)),
                Some(opener.clone())
            );

            for activation in ["enter", "space"] {
                cx.simulate_keystrokes(activation);
                // GPUI's native button activation completes on key-up. The
                // keystroke helper sends only key-down, so dispatch the release
                // as well, just as the window receives a physical key press.
                cx.update(|window, app| {
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                            keystroke: gpui::Keystroke::parse(activation).unwrap(),
                        }),
                        app,
                    );
                });
                cx.run_until_parked();
                assert!(
                    chat.read_with(cx, |this, _| this.lightbox.is_some()),
                    "{activation} opens the focused thumbnail (Application Vim: {application_vim})"
                );
                for navigation in ["tab", "tab", "shift-tab", "shift-tab"] {
                    cx.simulate_keystrokes(navigation);
                    cx.run_until_parked();
                    cx.update(|window, app| {
                        assert!(
                            chat.read(app).lightbox_focus.contains_focused(window, app),
                            "{navigation} stays inside the image dialog"
                        );
                    });
                }
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(chat.read_with(cx, |this, _| this.lightbox.is_none()));
                assert_eq!(
                    cx.update(|window, app| window.focused(app)),
                    Some(opener.clone())
                );
            }

            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            assert_ne!(
                cx.update(|window, app| window.focused(app)),
                Some(opener.clone())
            );
            cx.simulate_keystrokes("shift-tab");
            cx.run_until_parked();
            assert_eq!(cx.update(|window, app| window.focused(app)), Some(opener));
        }
    }

    #[gpui::test]
    fn leaving_a_task_closes_its_image_and_discards_stale_focus(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        for application_vim in [false, true] {
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.set_application_vim_enabled(application_vim, cx);
                this.replace_timeline(vec![image_message("screenshot", "Screenshot", &["shot"])]);
                this.attachment_images
                    .insert("shot".into(), sized_image(300, 2000));
            });
            press(cx, "attachment-thumbnail-shot");
            cx.run_until_parked();
            chat.read_with(cx, |this, _| {
                assert!(this.lightbox.is_some());
                assert!(this.lightbox_previous_focus.is_some());
            });
            chat.update(cx, |this, cx| {
                this.clear_selected_session_presentation(cx);
                cx.notify();
            });
            cx.run_until_parked();
            assert!(cx.debug_bounds("lightbox").is_none());
            cx.update(|window, app| {
                let this = chat.read(app);
                assert!(this.lightbox.is_none());
                assert!(!this.lightbox_focus_pending);
                assert!(this.lightbox_previous_focus.is_none());
                let expected = if application_vim {
                    this.application_focus.clone()
                } else {
                    Some(this.composer.as_ref().unwrap().read(app).focus_handle(app))
                };
                assert_eq!(
                    window.focused(app),
                    expected,
                    "navigation restores the new screen's live focus"
                );
            });
        }
    }

    #[gpui::test]
    fn late_project_trust_waits_until_the_image_preview_closes(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |this, _| {
            this.replace_timeline(vec![image_message("screenshot", "Screenshot", &["shot"])]);
            this.attachment_images
                .insert("shot".into(), sized_image(300, 2000));
        });
        press(cx, "attachment-thumbnail-shot");
        cx.run_until_parked();
        let trust = AgentProjectTrustStatus {
            path: absolute_fixture_root("late-trust"),
            decision: None,
            available: true,
            protected_features: vec![maple_agent::agent::AgentProjectTrustFeature::SystemPrompt],
        };
        // Mirror a project-trust response arriving asynchronously after the
        // preview took the keyboard. Its decision remains pending underneath.
        chat.update(cx, |this, cx| {
            this.trust_prompt = Some(trust.clone());
            this.dialog_focus.get_or_insert_with(|| cx.focus_handle());
            this.dialog_focus_pending = true;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("lightbox").is_some());
        assert!(cx.debug_bounds("trust-backdrop").is_none());
        cx.update(|window, app| {
            let this = chat.read(app);
            assert!(this.lightbox_focus.contains_focused(window, app));
            assert!(this.dialog_focus_pending);
            assert_eq!(this.trust_prompt.as_ref(), Some(&trust));
        });

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("lightbox").is_none());
        assert!(cx.debug_bounds("trust-backdrop").is_some());
        cx.update(|window, app| {
            let this = chat.read(app);
            assert!(this.lightbox.is_none());
            assert_eq!(this.trust_prompt.as_ref(), Some(&trust));
            assert!(!this.dialog_focus_pending);
            assert_eq!(window.focused(app), this.dialog_focus.clone());
        });
    }

    /// The lightbox draws in a debug build, where gpui asserts each
    /// element has at most one tooltip, and Escape closes it.
    #[gpui::test]
    fn test_lightbox_draws_and_escape_closes_it(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, cx| {
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes());
            this.open_lightbox(Arc::new(image), cx);
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        chat.update(cx, |this, cx| {
            assert!(this.lightbox.is_some());
            this.escape(cx);
            assert!(this.lightbox.is_none());
        });
    }

    #[gpui::test]
    fn test_paste_image_stages_a_draft(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes());
            this.paste_image(image, cx);
            assert_eq!(this.draft_attachments.len(), 1);
            assert_eq!(this.draft_attachments[0].name, "pasted-1.png");
            // The stable copy is made off the UI thread; the draft is staged at
            // once and cannot be sent until it lands.
            assert!(!this.draft_attachments[0].ready());
            assert!(this.notice.is_none());
        });
    }

    #[gpui::test]
    fn test_paste_image_rejects_unsupported_format(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            let image = gpui::Image::from_bytes(gpui::ImageFormat::Gif, b"GIF89a".to_vec());
            this.paste_image(image, cx);
            assert!(this.draft_attachments.is_empty());
            assert!(
                this.notice
                    .as_ref()
                    .is_some_and(|notice| notice.resolve().contains("not a PNG, JPEG, or WebP"))
            );
        });
    }

    #[gpui::test]
    fn test_paste_image_respects_limit(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let screen = screen(cx);
        screen.update(cx, |this, cx| {
            for _ in 0..=MAX_DRAFT_ATTACHMENTS {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes());
                this.paste_image(image, cx);
            }
            assert_eq!(this.draft_attachments.len(), MAX_DRAFT_ATTACHMENTS);
            assert!(
                this.notice
                    .as_ref()
                    .is_some_and(|notice| notice.resolve().contains("at most"))
            );
        });
    }

    /// The sidebar list builds its rows by updating the chat entity from
    /// inside the list callback during a draw; that must be legal and
    /// must only build the rows in view.
    #[gpui::test]
    fn test_sidebar_list_draws_rows_from_the_entity(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct SidebarHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for SidebarHost {
            fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(300.))
                    .h(px(400.))
                    .flex()
                    .flex_col()
                    .child(self.chat.read(cx).sidebar.clone())
            }
        }

        // This gpui's test scheduler flags activity on other threads unless
        // parking is allowed; the backend runtime and attachment worker run on tokio.
        cx.executor().allow_parking();
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            let mut this = ChatScreen::new_inner_for_test(backend, "user".to_string(), cx);
            this.selected_session = Some("s1".to_string());
            this.sessions = (0..200)
                .map(|n| summary(&format!("s{n}"), &format!("Task {n}")))
                .collect();
            this.sync_sidebar(cx);
            this
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| SidebarHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(300.), px(400.)));
        cx.update(|_window, app| {
            let sidebar = chat.read(app).sidebar.read(app);
            assert_eq!(sidebar.list().item_count(), sidebar.entries().len());
            assert_eq!(
                sidebar.vim_target(0),
                None,
                "the sidebar must not build an application-navigation cache while it is off"
            );
            assert_eq!(sidebar.vim_target(1), None);
            let top = sidebar.list().logical_scroll_top();
            assert_eq!(top.item_ix, 0);
        });
        // The list scrolls: a wheel moves the logical top down the rows.
        let center = cx.update(|window, _cx| window.bounds().center());
        cx.simulate_event(gpui::ScrollEvent {
            position: center,
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-300.))),
            ..Default::default()
        });
        cx.update(|_window, app| {
            let top = chat.read(app).sidebar.read(app).list().logical_scroll_top();
            assert!(
                top.item_ix > 0,
                "wheel must scroll the sidebar, got {top:?}"
            );
        });
    }

    #[gpui::test]
    fn test_application_vim_off_keeps_chat_projection_empty(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.set_application_vim_enabled(false, cx);
            this.sessions = vec![summary("s1", "Task")];
            this.sync_sidebar(cx);
            this.replace_timeline(vec![
                user_item("u1", "question"),
                item("a1", "message", Some("answer")),
            ]);

            assert!(
                this.application_vim_projection_is_empty(cx),
                "loading a timeline and rebuilding the sidebar must not populate disabled navigation state"
            );

            this.set_application_vim_enabled(true, cx);
            assert!(!this.application_vim_projection_is_empty(cx));
            this.set_application_vim_enabled(false, cx);
            assert!(
                this.application_vim_projection_is_empty(cx),
                "disabling the feature must release its cached projection"
            );
        });
    }

    /// A transcript several screens tall, in rows of varying height.
    fn long_timeline() -> Vec<AgentTimelineItem> {
        (0..120)
            .map(|i| {
                item(
                    &format!("m{i}"),
                    "message",
                    Some(&format!(
                        "Message {i}\n\n{}",
                        "lorem ipsum dolor sit amet ".repeat(8 + i % 5 * 10)
                    )),
                )
            })
            .collect()
    }

    fn wheel_pixels(dy: f32) -> gpui::ScrollDelta {
        gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(dy)))
    }

    fn wheel_at(cx: &mut gpui::VisualTestContext, x: f32, y: f32, delta: gpui::ScrollDelta) {
        cx.simulate_event(gpui::ScrollEvent {
            position: gpui::point(px(x), px(y)),
            delta,
            ..Default::default()
        });
        cx.run_until_parked();
    }

    /// The row at the top of the viewport, which a wheel up keeps on
    /// screen.
    fn reference_row(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) -> usize {
        cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top().item_ix)
    }

    /// Where transcript row `ix` sits in the window, while it is on screen.
    fn row_top(
        chat: &Entity<ChatScreen>,
        cx: &mut gpui::VisualTestContext,
        ix: usize,
    ) -> Option<gpui::Pixels> {
        cx.update(|_window, app| {
            chat.read(app)
                .list_state
                .bounds_for_item(ix)
                .map(|bounds| bounds.top())
        })
    }

    fn following_tail(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) -> bool {
        cx.update(|_window, app| chat.read(app).list_state.is_following_tail())
    }

    fn redraw_chat(chat: &Entity<ChatScreen>, cx: &mut gpui::VisualTestContext) {
        chat.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }

    /// In the 1200 px test window the transcript and the composer share
    /// the middle 900 px column. A wheel that nothing under the pointer
    /// takes scrolls the transcript exactly as far as a wheel over the
    /// transcript itself: the margins, the gutter beside the text, the
    /// scrollbar strip, the space beside the composer. The header and the
    /// composer keep their own wheel.
    #[gpui::test]
    fn test_wheel_anywhere_in_the_pane_scrolls_the_transcript(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(long_timeline());
        });
        // Off the tail, so a row near the top is a fixed point.
        wheel_at(cx, 600., 300., wheel_pixels(400.));
        for (place, x, y, moves) in [
            ("the transcript", 600., 300., 100.),
            // Past the collapsed rail.
            ("the left margin", 80., 300., 100.),
            ("the gutter beside the text", 160., 300., 100.),
            ("the scrollbar strip", 1195., 300., 100.),
            ("the margin beside the composer", 1150., 790., 100.),
            ("the header", 600., 20., 0.),
            ("the composer", 600., 790., 0.),
        ] {
            let ix = reference_row(&chat, cx);
            let before = row_top(&chat, cx, ix).expect("the reference row is on screen");
            wheel_at(cx, x, y, wheel_pixels(100.));
            let after = row_top(&chat, cx, ix).expect("the reference row is on screen");
            assert_eq!(after - before, px(moves), "a wheel over {place}");
        }

        // Lines use the list's 20 px line.
        let ix = reference_row(&chat, cx);
        let before = row_top(&chat, cx, ix).expect("the reference row is on screen");
        wheel_at(
            cx,
            1150.,
            790.,
            gpui::ScrollDelta::Lines(gpui::point(0., 3.)),
        );
        let after = row_top(&chat, cx, ix).expect("the reference row is on screen");
        assert_eq!(after - before, px(60.), "three lines beside the composer");

        // Up lets go of the tail; back at the bottom, the list takes it again.
        assert!(!following_tail(&chat, cx));
        for _ in 0..10 {
            wheel_at(cx, 1150., 790., wheel_pixels(-400.));
        }
        assert!(
            following_tail(&chat, cx),
            "a wheel down to the end beside the composer takes the tail again"
        );
    }

    /// The transcript list is only as wide as its column, so on a wide
    /// window opening the sidebar (or resizing) keeps every measured row:
    /// the scroll range holds and the scrollbar thumb dragged to the top
    /// reaches the first row.
    #[gpui::test]
    fn test_sidebar_toggle_keeps_the_transcript_measured(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(vec![item("m0", "message", Some("hello"))]);
        });
        // A task opened after the first layout, with row estimates.
        cx.update(|_window, app| {
            chat.update(app, |chat, cx| {
                chat.replace_timeline(long_timeline());
                cx.notify();
            })
        });
        cx.run_until_parked();
        for _ in 0..10 {
            wheel_at(cx, 600., 300., wheel_pixels(400.));
        }
        let range = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| chat.read(app).list_state.max_offset_for_scrollbar().y)
        };
        let before = range(cx);
        cx.update(|_window, app| {
            chat.update(app, |chat, cx| chat.set_sidebar_collapsed(false, cx))
        });
        cx.run_until_parked();
        assert_eq!(
            range(cx),
            before,
            "opening the sidebar keeps the measured rows"
        );

        cx.update(|_window, app| {
            chat.update(app, |chat, cx| {
                chat.list_state
                    .set_offset_from_scrollbar(gpui::point(px(0.), px(0.)));
                cx.notify();
            })
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top().item_ix),
            0,
            "the thumb dragged to the top reaches the first row"
        );
    }

    /// Reaching the top during a scrollbar drag waits for mouse-up, then
    /// loads older history without leaving a button above the transcript.
    #[gpui::test]
    fn test_scrollbar_drag_defers_older_history_until_release(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            let rows = long_timeline()
                .into_iter()
                .enumerate()
                .map(|(seq, mut item)| {
                    item.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                        task_id: "s1".to_string(),
                        rows_epoch: 1,
                        row_seq: seq as i64 + 100,
                        update_seq: 0,
                    });
                    item
                })
                .collect();
            chat.replace_timeline(rows);
            chat.pages.before = true;
        });
        redraw_chat(&chat, cx);
        chat.update(cx, |chat, _| {
            assert!(!chat.pages.loading && chat.pages.top_load.is_none());
            assert!(chat.notice.is_none());
        });
        assert!(cx.debug_bounds("history-older").is_none());

        // A scrollbar drag moves the list without a wheel event.
        chat.update(cx, |chat, _| {
            chat.list_state.scrollbar_drag_started();
            chat.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
        });
        redraw_chat(&chat, cx);
        chat.update(cx, |chat, _| {
            assert!(!chat.pages.loading && chat.pages.top_load.is_none());
            assert!(chat.notice.is_none());
        });

        // The scrollbar's mouse-up releases the drag and notifies the view.
        chat.update(cx, |chat, _| chat.list_state.scrollbar_drag_ended());
        redraw_chat(&chat, cx);
        redraw_chat(&chat, cx);
        chat.update(cx, |chat, _| {
            // Still in flight, or already refused by the test backend.
            assert!(
                chat.pages.loading || chat.notice.is_some(),
                "releasing the drag asks for the older page"
            );
        });
    }

    /// After a completed top-load attempt, a list wheel retries older history
    /// only after GPUI releases the list's mutable borrow.
    #[gpui::test]
    fn test_wheel_retry_does_not_reenter_transcript_list(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            let rows = long_timeline()
                .into_iter()
                .enumerate()
                .map(|(seq, mut item)| {
                    item.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                        task_id: "s1".to_string(),
                        rows_epoch: 1,
                        row_seq: seq as i64 + 100,
                        update_seq: 0,
                    });
                    item
                })
                .collect();
            chat.replace_timeline(rows);
            chat.pages.before = true;
        });
        redraw_chat(&chat, cx);

        // Render will not repeat the attempt for this row count, but the
        // list's own scroll callback still asks when its visible range is
        // near the top. Set this after the first layout so an earlier render
        // at the tail cannot clear the attempt marker.
        chat.update(cx, |chat, _| {
            chat.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            chat.pages.top_load = Some(chat.timeline.len());
        });
        redraw_chat(&chat, cx);
        chat.update(cx, |chat, _| {
            assert_eq!(chat.pages.top_load, Some(chat.timeline.len()));
            assert!(!chat.pages.loading);
            assert!(chat.notice.is_none());
        });

        wheel_at(cx, 600., 300., wheel_pixels(100.));

        chat.update(cx, |chat, _| {
            assert!(
                chat.pages.loading || chat.notice.is_some(),
                "the wheel retries older history after the list borrow is released"
            );
        });
    }

    /// A short loaded page is already at the top and cannot scroll to ask.
    #[gpui::test]
    fn test_unscrollable_transcript_loads_older_history(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            let mut row = item("m0", "message", Some("Latest loaded message"));
            row.persisted = Some(maple_agent::agent::AgentPersistedRowIdentity {
                task_id: "s1".to_string(),
                rows_epoch: 1,
                row_seq: 100,
                update_seq: 0,
            });
            chat.replace_timeline(vec![row]);
            chat.pages.before = true;
        });
        redraw_chat(&chat, cx);
        redraw_chat(&chat, cx);
        chat.update(cx, |chat, _| {
            assert!(
                chat.pages.loading || chat.notice.is_some(),
                "an unscrollable page asks for older history"
            );
        });
        assert!(cx.debug_bounds("history-older").is_none());
    }

    /// At the bottom the list's scroll top names no row. A wheel beside
    /// the composer still reports the rows on screen, the same rows the
    /// list's own wheel reports, so images in view keep loading.
    #[gpui::test]
    fn test_wheel_at_the_bottom_reports_the_rows_on_screen(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(
                (0..40)
                    .map(|i| item(&format!("m{i}"), "message", Some(&format!("Short {i}"))))
                    .collect(),
            );
        });
        let viewport = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| chat.read(app).attachment_viewport.clone())
        };
        wheel_at(cx, 600., 300., wheel_pixels(-100.));
        let from_list = viewport(cx);
        assert!(
            from_list.len() > 10,
            "many short rows are on screen, got {from_list:?}"
        );
        cx.update(|_window, app| chat.update(app, |chat, _cx| chat.attachment_viewport = 0..0));
        wheel_at(cx, 1150., 790., wheel_pixels(-100.));
        assert_eq!(viewport(cx), from_list);
    }

    /// An open image covers the screen: a wheel anywhere leaves the
    /// transcript underneath where it was.
    #[gpui::test]
    fn test_open_lightbox_holds_the_transcript(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(long_timeline());
        });
        wheel_at(cx, 600., 300., wheel_pixels(400.));
        cx.update(|_window, app| {
            chat.update(app, |chat, cx| {
                let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, png_bytes());
                chat.open_lightbox(Arc::new(image), cx);
            })
        });
        cx.run_until_parked();
        let ix = reference_row(&chat, cx);
        let before = row_top(&chat, cx, ix);
        for (x, y) in [(600., 300.), (40., 300.), (1150., 790.)] {
            wheel_at(cx, x, y, wheel_pixels(100.));
        }
        assert_eq!(row_top(&chat, cx, ix), before);
    }

    /// A message being sent shows in a bubble that scrolls itself. A
    /// wheel over the bubble scrolls only the bubble; one beside it, the
    /// transcript.
    #[gpui::test]
    fn test_sending_bubble_keeps_its_wheel(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(long_timeline());
            chat.sending_previews.insert(
                "send-1".to_string(),
                sending::SendPreview::new(
                    Some("s1".to_string()),
                    &"A long message\n".repeat(40),
                    &[],
                ),
            );
        });
        wheel_at(cx, 600., 200., wheel_pixels(400.));
        let bubble = cx
            .debug_bounds("pending-send-body")
            .expect("the bubble shows");
        let (x, y) = (f32::from(bubble.center().x), f32::from(bubble.center().y));
        let ix = reference_row(&chat, cx);
        let before = row_top(&chat, cx, ix).expect("the reference row is on screen");
        wheel_at(cx, x, y, wheel_pixels(-100.));
        assert_eq!(
            row_top(&chat, cx, ix),
            Some(before),
            "a wheel over the bubble leaves the transcript alone"
        );
        wheel_at(cx, f32::from(bubble.left()) - 100., y, wheel_pixels(100.));
        assert_eq!(
            row_top(&chat, cx, ix).map(|after| after - before),
            Some(px(100.)),
            "a wheel beside the bubble scrolls the transcript"
        );
    }

    /// A question card keeps its own wheel like the composer; the space
    /// beside it scrolls the transcript.
    #[gpui::test]
    fn test_question_card_keeps_its_wheel(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.sidebar_collapsed = true;
            chat.replace_timeline(long_timeline());
            chat.pending_questions = vec![crate::backend::PendingQuestion {
                session_id: "s1".to_string(),
                request_id: "q1".to_string(),
                questions: vec![maple_agent::agent::AgentQuestion {
                    multi_select: false,
                    id: "pick".to_string(),
                    header: "Question".to_string(),
                    question: "Which one?".to_string(),
                    options: Vec::new(),
                    permission: None,
                }],
            }];
        });
        wheel_at(cx, 600., 200., wheel_pixels(400.));
        let card = cx
            .debug_bounds("question-card")
            .expect("the question card shows");
        let y = f32::from(card.center().y);
        let ix = reference_row(&chat, cx);
        let before = row_top(&chat, cx, ix).expect("the reference row is on screen");
        wheel_at(cx, f32::from(card.center().x), y, wheel_pixels(100.));
        assert_eq!(
            row_top(&chat, cx, ix),
            Some(before),
            "a wheel over the card leaves the transcript alone"
        );
        wheel_at(cx, 80., y, wheel_pixels(100.));
        assert_eq!(
            row_top(&chat, cx, ix).map(|after| after - before),
            Some(px(100.)),
            "a wheel beside the card scrolls the transcript"
        );
    }

    #[gpui::test]
    fn test_streaming_chunk_keeps_wheel_scrolling_up(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        assert_streaming_chunk_keeps_wheel_scrolling_up(cx, false);
    }

    #[gpui::test]
    fn test_application_vim_streaming_chunk_keeps_wheel_scrolling_up(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        assert_streaming_chunk_keeps_wheel_scrolling_up(cx, true);
    }

    fn assert_streaming_chunk_keeps_wheel_scrolling_up(
        cx: &mut TestAppContext,
        application_vim_enabled: bool,
    ) {
        /// A paragraph long enough to need real vertical space when rendered.
        const PARA: &str = "The quick brown fox jumps over the lazy dog. \
            Pack my box with five dozen liquor jugs. How vexingly quick daft zebras jump! ";

        // Hosts only the transcript so the list gets a realistic viewport,
        // independent of the rest of the screen's layout.
        struct TranscriptHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for TranscriptHost {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                // Fixed size: the test window's own bounds are not applied
                // to the root view in the harness, and a percentage height
                // collapses to zero.
                div().w(px(1200.)).h(px(800.)).flex().flex_col().child(
                    self.chat
                        .update(cx, |chat, cx| chat.render_transcript(window, cx)),
                )
            }
        }

        let chat = cx.new(move |cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            let mut this = ChatScreen::new_inner_for_test(backend, "user".to_string(), cx);
            this.selected_session = Some("s1".to_string());
            this.application_vim_enabled = application_vim_enabled;
            this.application_focus = application_vim_enabled.then(|| cx.focus_handle());
            this
        });

        // A long history, then a streaming answer that is already tall
        // while the view is pinned to the newest item.
        chat.update(cx, |this, _cx| {
            let mut timeline = Vec::new();
            for i in 0..20 {
                timeline.push(item(
                    &format!("u{i}"),
                    "message",
                    Some(&format!("User {i} {PARA}")),
                ));
                timeline.push(item(
                    &format!("a{i}"),
                    "message",
                    Some(&format!("Reply {i} {PARA}{PARA}")),
                ));
            }
            this.replace_timeline(timeline);
            this.apply_timeline_item("s1", item("stream", "message", Some("Answer: ")));
            for _ in 0..30 {
                this.apply_timeline_item(
                    "s1",
                    AgentTimelineItem {
                        merge: "append".to_string(),
                        text: Some(PARA.repeat(3)),
                        ..item("stream", "message", None)
                    },
                );
            }
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| TranscriptHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        let center = cx.update(|window, _cx| window.bounds().center());

        let pinned = cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top());
        assert_eq!(
            (pinned.item_ix, pinned.offset_in_item),
            (41, px(0.)),
            "the transcript must start pinned to the newest item, got {pinned:?}"
        );

        let wheel_up = |cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(gpui::ScrollEvent {
                position: center,
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(100.))),
                ..Default::default()
            });
        };

        // Control: an idle wheel moves the viewport up.
        wheel_up(cx);
        let moved = cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top());
        assert_ne!(
            (moved.item_ix, moved.offset_in_item),
            (pinned.item_ix, pinned.offset_in_item),
            "an idle wheel must move the viewport, got {moved:?}"
        );

        // A streamed chunk lands. No repaint runs before the user's wheel
        // event, exactly like a frame that is still pending.
        cx.update(|_window, app| {
            chat.update(app, |this, cx| {
                this.apply_incoming_item(
                    "s1",
                    AgentTimelineItem {
                        merge: "append".to_string(),
                        text: Some(PARA.to_string()),
                        ..item("stream", "message", None)
                    },
                    cx,
                );
            })
        });
        wheel_up(cx);

        let after = cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top());
        assert_ne!(
            (after.item_ix, after.offset_in_item),
            (pinned.item_ix, pinned.offset_in_item),
            "a wheel between a streamed chunk and the next paint must move the viewport up, got {after:?}"
        );

        // The row at the top of the viewport changes in place. The list
        // remeasures it rather than splicing, so the scroll anchor (row and
        // offset within it) stays exactly where the user left it.
        let anchored_id = match after.item_ix {
            40 => "stream".to_string(),
            ix if ix % 2 == 0 => format!("u{}", ix / 2),
            ix => format!("a{}", ix / 2),
        };
        cx.update(|_window, app| {
            chat.update(app, |this, cx| {
                this.apply_incoming_item(
                    "s1",
                    AgentTimelineItem {
                        merge: "append".to_string(),
                        text: Some(PARA.to_string()),
                        ..item(&anchored_id, "message", None)
                    },
                    cx,
                );
            })
        });
        let held = cx.update(|_window, app| chat.read(app).list_state.logical_scroll_top());
        assert_eq!(
            (held.item_ix, held.offset_in_item),
            (after.item_ix, after.offset_in_item),
            "a row changing under the viewport must not move the scroll anchor, got {held:?}"
        );
    }

    /// Plain typing while the transcript holds focus must land in the
    /// composer, including the first character, without a click first.
    /// Chords and enter/tab keep their meaning instead of stealing focus.
    #[gpui::test]
    fn test_typing_with_transcript_focused_lands_in_composer(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        // Hosts the whole screen so the chat root's key listener is on the
        // dispatch path, exactly like the real window.
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            ChatScreen::new(backend, "user".to_string(), cx)
        });
        chat.update(cx, |this, _cx| {
            // The real constructor bootstraps and may open the project-trust
            // dialog; that modal would take the keys.
            this.trust_prompts = false;
            this.selected_session = Some("s1".to_string());
            this.replace_timeline(vec![user_item("u1", "hello")]);
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        let transcript_focus =
            cx.update(|_window, app| chat.read(app).transcript_focus.clone().unwrap());
        let composer_handle =
            cx.update(|_window, app| chat.read(app).composer.clone().unwrap().focus_handle(app));

        // Focus the transcript the way a text-selection press does.
        cx.update(|window, app| window.focus(&transcript_focus, app));

        // Typing routes straight into the composer, first character
        // included; the second arrives through the normal input path.
        cx.simulate_input("hi");
        cx.update(|_window, app| {
            chat.update(app, |this, cx| {
                assert_eq!(this.composer.as_ref().unwrap().read(cx).text(), "hi");
            })
        });
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(composer_handle.clone()),
            "typing must move focus to the composer"
        );

        // A modifier chord keeps focus where it is.
        cx.update(|window, app| window.focus(&transcript_focus, app));
        cx.simulate_keystrokes("alt-h");
        cx.update(|_window, app| {
            chat.update(app, |this, cx| {
                assert_eq!(this.composer.as_ref().unwrap().read(cx).text(), "hi");
            })
        });
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(transcript_focus.clone()),
            "a chord must not steal focus from the transcript"
        );

        // Enter and tab never route to the composer, even where the
        // platform reports a key_char for them.
        cx.simulate_keystrokes("enter tab");
        cx.update(|_window, app| {
            chat.update(app, |this, cx| {
                assert_eq!(this.composer.as_ref().unwrap().read(cx).text(), "hi");
            })
        });
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(transcript_focus),
            "enter and tab must not steal focus from the transcript"
        );
    }

    #[gpui::test]
    fn test_application_vim_moves_over_the_semantic_transcript_projection(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        // This gpui's test scheduler flags activity on other threads unless
        // parking is allowed; the backend runtime and attachment worker run on tokio.
        cx.executor().allow_parking();
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_inner_for_test(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.application_vim_enabled = true;
            chat.application_focus = Some(cx.focus_handle());
            chat.screen_focus_pending = true;
            chat.booting = false;

            let mut assistant = item("a1", "message", Some("answer"));
            assistant.role = Some("assistant".to_string());
            chat.replace_timeline(vec![
                user_item("u1", "question"),
                item("internal", "internal", Some("state")),
                item("empty", "message", Some("   ")),
                todo_item("todo", serde_json::json!([])),
                assistant,
                item("tool", "tool", None),
            ]);
            chat
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        assert_eq!(
            cx.update(|_window, app| chat.read(app).navigable_timeline_ids()),
            vec!["u1", "a1", "tool"]
        );
        assert_eq!(
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned)),
            Some("tool".to_string()),
            "a fresh semantic projection follows its newest visible item"
        );

        cx.simulate_keystrokes("g g");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned)),
            Some("u1".to_string())
        );
        cx.simulate_keystrokes("2 j");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned)),
            Some("tool".to_string()),
            "counts apply to semantic rows and skip non-renderable backing items"
        );
        cx.simulate_keystrokes("k");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned)),
            Some("a1".to_string())
        );

        // Expanding a transcript leaf is an expected Vim no-op, not an
        // application error that should leave a persistent banner behind.
        chat.update(cx, |this, _cx| this.notice = None);
        cx.simulate_keystrokes("l");
        cx.update(|_window, app| {
            let chat = chat.read(app);
            assert_eq!(chat.selected_transcript_id(), Some("a1"));
            assert!(chat.notice.is_none());
        });

        // The first move reaches the sidebar; repeating it at the left edge
        // is likewise a silent boundary no-op.
        cx.simulate_keystrokes("ctrl-w h");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).application_vim.region),
            crate::ui::chat::navigation::ChatRegion::Sidebar
        );
        cx.simulate_keystrokes("ctrl-w h");
        cx.update(|_window, app| {
            let chat = chat.read(app);
            assert_eq!(
                chat.application_vim.region,
                crate::ui::chat::navigation::ChatRegion::Sidebar
            );
            assert!(chat.notice.is_none());
        });
    }

    /// Each activity chunk is a keyboard row; assistant messages between
    /// chunks remain readable regardless of either disclosure's state.
    #[gpui::test]
    fn test_application_vim_opens_chunks_independently_from_their_lines(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |chat, cx| {
            chat.set_application_vim_enabled(false, cx);
            chat.tool_details = false;
            chat.replace_timeline(vec![
                user_item("u1", "question"),
                AgentTimelineItem {
                    input: Some(serde_json::json!({"command": "ls"})),
                    ..item("call", "tool", None)
                },
                item("thought", "thinking", Some("reasoning")),
                item("a1", "message", Some("Interim answer")),
                item("later", "tool", None),
                item("later-thought", "thinking", Some("more reasoning")),
                item("a2", "message", Some("Final answer")),
            ]);
            chat.set_application_vim_enabled(true, cx);
        });
        let rows = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| chat.read(app).navigable_timeline_ids())
        };
        let selected = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned))
        };
        let messages_shown = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            for id in ["timeline-row-a1", "timeline-row-a2"] {
                assert!(cx.debug_bounds(id).is_some(), "{id} stays visible");
            }
        };

        assert_eq!(rows(cx), ["u1", "call", "a1", "later", "a2"]);
        assert!(cx.debug_bounds("tool-card").is_none());
        messages_shown(cx);
        cx.simulate_keystrokes("g g j l");
        assert_eq!(rows(cx), ["u1", "call", "thought", "a1", "later", "a2"]);
        cx.simulate_keystrokes("l");
        cx.run_until_parked();
        let detail_height = cx.debug_bounds("tool-card").unwrap().size.height;
        chat.update(cx, |chat, _| {
            assert!(chat.toggled_tools.contains("call"));
            assert!(!chat.chunk_open(4));
        });
        cx.simulate_keystrokes("j");
        assert_eq!(selected(cx).as_deref(), Some("thought"));

        // A pointer fold moves a hidden selection to its own chunk header,
        // and does not clear the individual tool's disclosure choice.
        press(cx, "activity-chunk-call");
        assert_eq!(selected(cx).as_deref(), Some("call"));
        assert_eq!(rows(cx), ["u1", "call", "a1", "later", "a2"]);
        assert!(cx.debug_bounds("tool-card").is_none());
        messages_shown(cx);
        press(cx, "activity-chunk-later");
        assert_eq!(
            rows(cx),
            ["u1", "call", "a1", "later", "later-thought", "a2"]
        );
        chat.update(cx, |chat, _| {
            assert!(!chat.chunk_open(1));
            assert!(chat.chunk_open(4));
            assert!(chat.toggled_tools.contains("call"));
            assert!(!chat.toggled_tools.contains("later"));
        });
        messages_shown(cx);

        cx.simulate_keystrokes("g g 3 j h");
        assert_eq!(selected(cx).as_deref(), Some("later"));
        assert_eq!(rows(cx), ["u1", "call", "a1", "later", "a2"]);
        press(cx, "activity-chunk-call");
        chat.update(cx, |chat, _| {
            assert!(chat.chunk_open(1));
            assert!(!chat.chunk_open(4));
            assert!(chat.toggled_tools.contains("call"));
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("tool-card").unwrap().size.height,
            detail_height,
            "reopening the chunk restores the tool's visible details"
        );
        messages_shown(cx);
    }

    #[gpui::test]
    fn folded_chunks_keep_live_rows_and_outcomes_under_one_turn_clock(cx: &mut TestAppContext) {
        use std::time::{Duration, Instant};

        use crate::ui::motion;
        use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};

        struct ResetClock;
        impl Drop for ResetClock {
            fn drop(&mut self) {
                motion::set_test_now(None);
            }
        }
        let _reset_clock = ResetClock;
        let began = Instant::now();
        motion::set_test_now(Some(began));
        cx.update(|cx| cx.set_reduce_motion(true));
        let (chat, cx) = chat_window(cx, |chat, _| {
            chat.tool_details = false;
            chat.summaries_enabled = false;
            chat.replace_timeline(vec![user_item("u1", "Run the checks")]);
        });
        let event = |event| AgentServiceEvent::Run {
            session_id: "s1".into(),
            run_id: "run-1".into(),
            event,
        };
        chat.update(cx, |chat, cx| {
            chat.handle_service_event(event(AgentRunEvent::Started), cx);
            chat.handle_service_event(
                event(AgentRunEvent::TimelineItem(item("call", "tool", None))),
                cx,
            );
        });
        motion::set_test_now(Some(began + Duration::from_secs(5)));
        chat.update(cx, |chat, cx| {
            chat.handle_service_event(
                event(AgentRunEvent::TimelineItem(item(
                    "a1",
                    "message",
                    Some("The first check is done; checking the rest."),
                ))),
                cx,
            );
            chat.handle_service_event(
                event(AgentRunEvent::TimelineItem(AgentTimelineItem {
                    status: Some("running".into()),
                    ..item("later", "tool", None)
                })),
                cx,
            );
            assert!(!chat.chunk_open(1));
            assert!(!chat.chunk_open(3));
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-status-later").is_some());
        assert!(cx.debug_bounds("timeline-row-a1").is_some());
        assert!(cx.debug_bounds("tool-card").is_none());

        motion::set_test_now(Some(began + Duration::from_secs(8)));
        chat.update(cx, |chat, cx| {
            chat.handle_service_event(
                event(AgentRunEvent::TimelineItem(item(
                    "live-thought",
                    "thinking",
                    Some("Another row arrives while this chunk is folded."),
                ))),
                cx,
            );
            assert_eq!(chat.turns.tail(), Some(1));
            assert!(!chat.chunk_open(3));
            assert_eq!(chat.navigable_timeline_ids(), ["u1", "call", "a1", "later"]);
            assert!(
                chat.turn_worked.is_empty(),
                "a new chunk does not end the turn"
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("thinking-title").is_none());
        assert!(cx.debug_bounds("timeline-row-a1").is_some());

        motion::set_test_now(Some(began + Duration::from_secs(13)));
        chat.update(cx, |chat, cx| {
            for (id, status) in [("call", "failed"), ("later", "cancelled")] {
                chat.handle_service_event(
                    event(AgentRunEvent::TimelineItem(AgentTimelineItem {
                        status: Some(status.into()),
                        ..item(id, "tool", None)
                    })),
                    cx,
                );
            }
            chat.handle_service_event(
                event(AgentRunEvent::TimelineItem(item(
                    "failure",
                    "error",
                    Some("One check failed."),
                ))),
                cx,
            );
            chat.handle_service_event(
                event(AgentRunEvent::Finished(AgentRunTerminal::Cancelled)),
                cx,
            );
            assert_eq!(chat.turn_worked.len(), 1);
            assert_eq!(chat.turn_worked.get("call"), Some(&Duration::from_secs(13)));
            assert!(!chat.chunk_open(1));
            assert!(!chat.chunk_open(3));
            assert_eq!(
                chat.turns.chunk(1).unwrap().state(false),
                Some(crate::ui::chat::step::StepState::Failed)
            );
            assert_eq!(
                chat.turns.chunk(3).unwrap().state(false),
                Some(crate::ui::chat::step::StepState::Stopped)
            );
            assert_eq!(
                chat.navigable_timeline_ids(),
                ["u1", "call", "a1", "later", "failure"]
            );
        });
        cx.run_until_parked();
        for selector in [
            "activity-status-call",
            "activity-status-later",
            "timeline-row-a1",
            "timeline-row-failure",
        ] {
            assert!(
                cx.debug_bounds(selector).is_some(),
                "{selector} remains visible"
            );
        }
        assert!(cx.debug_bounds("tool-card").is_none());
        assert!(cx.debug_bounds("thinking-title").is_none());
    }

    #[test]
    fn chunk_disclosure_motion_is_independent_and_settles_with_reduced_motion() {
        use std::time::Instant;

        use crate::ui::chat::transcript::RowMotion;
        use crate::ui::motion;

        let began = Instant::now();
        let midway = began + motion::REVEAL.duration / 2;
        let mut rows = RowMotion::default();
        rows.disclose("tool", true, began);
        rows.disclose_chunk("first", true, began);
        let progress = rows.chunk_disclosure("first", midway, false);
        assert!(progress > 0. && progress < 1.);
        assert_eq!(rows.chunk_disclosure("second", midway, false), 1.);
        rows.disclose_chunk("second", true, midway);
        assert_eq!(rows.chunk_disclosure("second", midway, false), 0.);
        assert_eq!(rows.chunk_disclosure("first", midway, false), progress);
        assert_eq!(rows.disclosure("tool", midway, false), progress);

        rows.rekey("first", "persisted-first");
        assert_eq!(
            rows.chunk_disclosure("persisted-first", midway, false),
            progress
        );
        rows.disclose_chunk("second", false, midway);
        assert_eq!(rows.chunk_disclosure("second", midway, false), 1.);
        assert_eq!(rows.disclosure("tool", midway, false), progress);
        assert_eq!(rows.chunk_disclosure("persisted-first", midway, true), 1.);
        assert!(!rows.settle(midway, true));
        assert_eq!(rows.chunk_disclosure("persisted-first", midway, false), 1.);
        assert_eq!(rows.disclosure("tool", midway, false), 1.);
    }

    #[gpui::test]
    fn test_application_vim_escape_assistant_focus_and_plain_command_count(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.application_vim_enabled = false;
            chat.composer_vim_enabled = false;
            if let Some(composer) = chat.composer.clone() {
                composer.update(cx, |input, cx| input.set_vim_enabled(false, cx));
            }
            let mut assistant = item("a1", "message", Some("answer"));
            assistant.role = Some("assistant".to_string());
            chat.replace_timeline(vec![
                user_item("u1", "question"),
                assistant,
                item("tool", "tool", None),
            ]);
            chat.set_application_vim_enabled(true, cx);
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        let application_focus =
            cx.update(|_window, app| chat.read(app).application_focus.clone().unwrap());
        let composer = cx.update(|_window, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_window, app| composer.read(app).focus_handle(app));

        // A plain command always cancels an unfinished application count.
        cx.update(|window, app| {
            chat.update(app, |this, cx| {
                this.application_vim.count.push(4);
                this.execute_command(commands::ChatCommand::ToggleSidebar, window, cx);
                assert_eq!(this.application_vim.count.pending(), None);
            });
        });

        // With composer Vim disabled, Escape hands focus back to the
        // application proxy instead of being swallowed by TextInput.
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.simulate_keystrokes("escape");
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(application_focus.clone())
        );

        // Once no focus transition consumes Escape, the same central route
        // still reaches Chat's legacy menu-close behavior. The project menu
        // is a new task's, so open it in one.
        chat.update(cx, |this, cx| {
            this.selected_session = None;
            this.toggle_root_menu(cx);
        });
        assert!(cx.update(|_window, app| { chat.read(app).popup.is_open(&ChatPopup::Project) }));
        cx.simulate_keystrokes("escape");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).popup.open_key().copied()),
            None
        );
        chat.update(cx, |this, cx| {
            this.selected_session = Some("s1".to_string());
            cx.notify();
        });

        // ga from composer Normal selects the newest assistant and returns
        // focus to the application proxy rather than leaving a stale chord
        // highlight behind in the editor.
        composer.update(cx, |input, cx| input.set_vim_enabled(true, cx));
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.simulate_keystrokes("g a");
        assert_eq!(
            cx.update(|_window, app| chat.read(app).selected_transcript_id().map(str::to_owned)),
            Some("a1".to_string())
        );
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(application_focus)
        );
    }

    #[gpui::test]
    fn test_application_vim_region_moves_follow_live_composer_focus(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.application_vim_enabled = false;
            chat.composer_vim_enabled = true;
            if let Some(composer) = chat.composer.clone() {
                composer.update(cx, |input, cx| input.set_vim_enabled(true, cx));
            }
            chat.replace_timeline(vec![user_item("u1", "question")]);
            chat.set_application_vim_enabled(true, cx);
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        let (composer_focus, application_focus) = cx.update(|_window, app| {
            let chat = chat.read(app);
            (
                chat.composer.clone().unwrap().focus_handle(app),
                chat.application_focus.clone().unwrap(),
            )
        });

        // Clicking the composer changes the real GPUI focus, but historically
        // left this bookmark on the sidebar. The chord must honor its focused
        // composer context rather than planning Left from the stale bookmark.
        chat.update(cx, |this, _cx| {
            this.application_vim.region = crate::ui::chat::navigation::ChatRegion::Sidebar;
            this.notice = None;
        });
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.simulate_keystrokes("ctrl-w h");
        cx.update(|window, app| {
            let chat = chat.read(app);
            assert_eq!(
                chat.application_vim.region,
                crate::ui::chat::navigation::ChatRegion::Sidebar
            );
            assert!(chat.notice.is_none());
            assert_eq!(window.focused(app), Some(application_focus.clone()));
        });

        // The same stale state must still plan Up from the focused composer
        // and land on its non-empty transcript.
        chat.update(cx, |this, _cx| {
            this.application_vim.region = crate::ui::chat::navigation::ChatRegion::Sidebar;
            this.notice = None;
        });
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.simulate_keystrokes("ctrl-w k");
        cx.update(|window, app| {
            let chat = chat.read(app);
            assert_eq!(
                chat.application_vim.region,
                crate::ui::chat::navigation::ChatRegion::Transcript
            );
            assert_eq!(chat.selected_transcript_id(), Some("u1"));
            assert!(chat.notice.is_none());
            assert_eq!(window.focused(app), Some(application_focus));
        });
    }

    #[gpui::test]
    fn test_application_vim_walks_and_presses_the_composer_controls(cx: &mut TestAppContext) {
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        use super::super::composer::ComposerControl;
        use crate::ui::chat::navigation::ChatRegion;
        let (chat, cx) = chat_window(cx, |chat, cx| {
            chat.selected_session = None;
            chat.composer_vim_enabled = true;
            if let Some(composer) = chat.composer.clone() {
                composer.update(cx, |input, cx| input.set_vim_enabled(true, cx));
            }
            chat.models = vec!["model-a".to_string(), "model-b".to_string()];
            chat.selected_model = Some("model-b".to_string());
            chat.set_application_vim_enabled(true, cx);
        });
        let (composer_focus, application_focus) = cx.update(|_window, app| {
            let chat = chat.read(app);
            (
                chat.composer.clone().unwrap().focus_handle(app),
                chat.application_focus.clone().unwrap(),
            )
        });
        let row = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, app| {
                let chat = chat.read(app);
                (
                    chat.application_vim.region,
                    chat.application_vim_selected_control(window),
                    window.focused(app),
                )
            })
        };

        // Ctrl-W j leaves the composer for its button row, on the first
        // control, `+`, with the keyboard on application Vim's focus proxy.
        cx.update(|window, app| window.focus(&composer_focus, app));
        cx.simulate_keystrokes("ctrl-w j");
        assert_eq!(
            row(cx),
            (
                ChatRegion::Controls,
                Some(ComposerControl::Add),
                Some(application_focus.clone())
            )
        );

        // A counted `l` walks right, from the box's row on to the strip
        // above it, and `h` back.
        cx.simulate_keystrokes("2 l");
        assert_eq!(row(cx).1, Some(ComposerControl::Integrations));
        cx.simulate_keystrokes("l");
        assert_eq!(row(cx).1, Some(ComposerControl::Mode));
        cx.simulate_keystrokes("h");
        assert_eq!(row(cx).1, Some(ComposerControl::Integrations));
        cx.simulate_keystrokes("h");
        assert_eq!(row(cx).1, Some(ComposerControl::Model));

        // Enter opens the model chip's panel; closing it returns to the row
        // on the same control. `+` opens its popover the same way.
        cx.simulate_keystrokes("enter");
        cx.update(|_window, app| {
            assert_eq!(chat.read(app).popup.open_key(), Some(&ChatPopup::Model));
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(
            row(cx),
            (
                ChatRegion::Controls,
                Some(ComposerControl::Model),
                Some(application_focus.clone())
            )
        );
        cx.simulate_keystrokes("g g enter");
        cx.update(|_window, app| {
            assert_eq!(chat.read(app).popup.open_key(), Some(&ChatPopup::Attach));
        });
        cx.simulate_keystrokes("escape");
        assert_eq!(row(cx).1, Some(ComposerControl::Add));

        // The row remembers its control across a trip to the composer, and
        // the sidebar sends `Ctrl-W l` back to it.
        cx.simulate_keystrokes("G ctrl-w k");
        assert_eq!(row(cx).2, Some(composer_focus.clone()));
        cx.simulate_keystrokes("ctrl-w j");
        assert_eq!(row(cx).1, Some(ComposerControl::Mode));
        cx.simulate_keystrokes("ctrl-w h");
        assert_eq!(row(cx).0, ChatRegion::Sidebar);
        cx.simulate_keystrokes("ctrl-w l");
        assert_eq!(
            row(cx),
            (
                ChatRegion::Controls,
                Some(ComposerControl::Mode),
                Some(application_focus)
            )
        );

        // Dictation joins the box's row only when transcription is
        // available, before the strip.
        chat.update(cx, |chat, cx| {
            chat.audio_caps.transcription = true;
            cx.notify();
        });
        cx.simulate_keystrokes("g g 2 l");
        assert_eq!(row(cx).1, Some(ComposerControl::Dictate));
        cx.simulate_keystrokes("l");
        assert_eq!(row(cx).1, Some(ComposerControl::Integrations));
    }

    #[gpui::test]
    fn test_application_vim_reconciles_stable_timeline_ids_per_task(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, _cx| {
            this.application_vim_enabled = true;
            this.replace_timeline(vec![
                item("a", "message", Some("a")),
                item("b", "message", Some("b")),
                item("c", "message", Some("c")),
            ]);
            assert_eq!(this.selected_transcript_id(), Some("c"));

            // Reordering keeps the stable ID. Removing it chooses the next
            // item from the old semantic order before falling back backward.
            this.replace_timeline(vec![
                item("c", "message", Some("c")),
                item("a", "message", Some("a")),
                item("b", "message", Some("b")),
            ]);
            assert_eq!(this.selected_transcript_id(), Some("c"));
            this.replace_timeline(vec![
                item("a", "message", Some("a")),
                item("b", "message", Some("b")),
            ]);
            assert_eq!(this.selected_transcript_id(), Some("a"));

            this.selected_session = Some("s2".to_string());
            this.replace_timeline(vec![
                item("x", "message", Some("x")),
                item("y", "message", Some("y")),
            ]);
            assert_eq!(this.selected_transcript_id(), Some("y"));

            this.selected_session = Some("s1".to_string());
            this.replace_timeline(vec![
                item("a", "message", Some("a")),
                item("b", "message", Some("b")),
            ]);
            assert_eq!(this.selected_transcript_id(), Some("a"));
        });
    }

    #[gpui::test]
    fn test_application_vim_follows_a_stream_to_its_newest_selectable_row(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            this.application_vim_enabled = true;
            this.replace_timeline(vec![user_item("u1", "question")]);
            assert_eq!(this.selected_transcript_id(), Some("u1"));

            this.apply_incoming_item("s1", item("a1", "message", Some("answer")), cx);
            assert_eq!(this.selected_transcript_id(), Some("a1"));

            // Rows the transcript does not show never take the selection.
            this.apply_incoming_item("s1", item("internal", "internal", Some("state")), cx);
            this.apply_incoming_item("s1", todo_item("todo", serde_json::json!([])), cx);
            assert_eq!(this.selected_transcript_id(), Some("a1"));

            this.apply_incoming_item("s1", item("tool", "tool", None), cx);
            assert_eq!(this.selected_transcript_id(), Some("tool"));
        });
    }

    #[gpui::test]
    fn test_returning_from_settings_reclaims_chat_focus_without_a_preference_change(
        cx: &mut TestAppContext,
    ) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let settings = crate::settings::AppSettings {
                application_vim_enabled: true,
                ..Default::default()
            };
            this.application_vim_enabled = true;
            this.screen_focus_pending = false;

            let _typography = crate::ui::typography::APPLY_LOCK.lock();
            this.apply_defaults(&settings, cx);

            assert!(
                this.screen_focus_pending,
                "the remounted Chat screen must not retain Settings' stale focus handle"
            );
        });
    }

    #[gpui::test]
    fn test_returning_from_settings_reclaims_standard_chat_focus(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let settings = crate::settings::AppSettings {
                application_vim_enabled: false,
                ..Default::default()
            };
            this.application_vim_enabled = false;
            this.screen_focus_pending = false;

            let _typography = crate::ui::typography::APPLY_LOCK.lock();
            this.apply_defaults(&settings, cx);

            assert!(
                this.screen_focus_pending,
                "Standard mode intentionally returns Settings focus to the Chat composer"
            );
        });
    }

    #[gpui::test]
    fn test_persisted_application_vim_starts_an_empty_chat_on_the_sidebar(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let chat = screen(cx);
        chat.update(cx, |this, _cx| {
            this.application_vim_enabled = true;
            this.application_vim = Default::default();

            this.initialize_application_vim_surface();

            assert_eq!(
                this.application_vim.region,
                crate::ui::chat::navigation::ChatRegion::Sidebar
            );
        });
    }

    #[gpui::test]
    fn project_picker_shows_only_three_most_recent_roots(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |this, _| {
            // The folder picker belongs to a new task.
            this.selected_session = None;
            let roots = [
                ("old", 1),
                ("second", 40),
                ("oldest", 0),
                ("newest", 50),
                ("third", 30),
            ]
            .into_iter()
            .map(|(name, last_used_ms)| {
                let mut root = recent_root(&absolute_fixture_root(name));
                root.last_used_ms = last_used_ms;
                root
            })
            .collect::<Vec<_>>();
            this.recent_roots = roots.clone();
            this.picker_projects_fixture =
                Some(roots.into_iter().map(|root| (None, root)).collect());
        });
        press(cx, "root-picker");
        assert!(cx.debug_bounds("root-choose").is_some());
        cx.simulate_keystrokes("down down");
        for name in ["newest", "second", "third"] {
            cx.simulate_keystrokes("down");
            assert_eq!(
                cx.update(|_, app| chat.read(app).popup.highlighted().cloned()),
                Some(gpui::ElementId::from(SharedString::from(format!(
                    "root-{}",
                    absolute_fixture_root(name)
                ))))
            );
        }
        cx.simulate_keystrokes("down");
        assert_eq!(
            cx.update(|_, app| chat.read(app).popup.highlighted().cloned()),
            Some(gpui::ElementId::from("root-scratch"))
        );
        chat.update(cx, |this, _| {
            assert_eq!(this.recent_roots.len(), 5);
            assert_eq!(this.recent_roots[0].path, absolute_fixture_root("old"));
        });
    }

    #[gpui::test]
    fn project_picker_caps_recents_per_computer(cx: &mut TestAppContext) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        chat.update(cx, |this, _| {
            let roots = [
                (None, "local-old", 10),
                (Some("remote"), "remote-new", 50),
                (None, "local-new", 40),
                (Some("remote"), "remote-next", 30),
                (Some("remote"), "remote-old", 20),
                (Some("remote"), "remote-fourth", 15),
                (None, "local-new", 39),
            ]
            .into_iter()
            .map(|(host, name, last_used_ms)| {
                let mut root = recent_root(name);
                root.last_used_ms = last_used_ms;
                (host.map(str::to_owned), root)
            })
            .collect();
            // Local results are immediately usable while a remote has not replied.
            let roots: Vec<_> = roots;
            this.merge_picker_projects(
                None,
                roots
                    .iter()
                    .filter(|(host, _)| host.is_none())
                    .map(|(_, root)| root.clone())
                    .collect(),
            );
            assert_eq!(this.picker_projects[0].1.path, "local-new");
            assert_eq!(this.picker_projects.len(), 2);
            this.merge_picker_projects(
                Some("remote".into()),
                roots
                    .into_iter()
                    .filter(|(host, _)| host.is_some())
                    .map(|(_, root)| root)
                    .collect(),
            );
            assert_eq!(
                this.picker_projects
                    .iter()
                    .map(|(_, root)| root.path.as_str())
                    .collect::<Vec<_>>(),
                [
                    "remote-new",
                    "local-new",
                    "remote-next",
                    "remote-old",
                    "local-old"
                ]
            );
            let mut third = recent_root("local-third");
            third.last_used_ms = 8;
            let mut fourth = recent_root("local-fourth");
            fourth.last_used_ms = 7;
            this.merge_picker_projects(None, vec![fourth, third]);
            assert_eq!(
                this.picker_projects
                    .iter()
                    .filter(|(host, _)| host.is_none())
                    .map(|(_, root)| root.path.as_str())
                    .collect::<Vec<_>>(),
                ["local-new", "local-old", "local-third"]
            );
        });
    }

    /// Ctrl-P opens the project menu, takes the focus off the composer,
    /// and walks its rows with plain arrow keys. Closing the menu gives
    /// the composer its focus back.
    #[gpui::test]
    fn test_project_menu_walks_with_arrows_and_application_vim_jk(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().w(px(1200.)).h(px(800.)).child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            // The project menu belongs to a new task.
            chat.selected_session = None;
            chat.recent_roots = vec![
                recent_root(&absolute_fixture_root("one")),
                recent_root(&absolute_fixture_root("two")),
            ];
            chat.picker_projects_fixture = Some(
                chat.recent_roots
                    .iter()
                    .cloned()
                    .map(|root| (None, root))
                    .collect(),
            );
            chat.booting = false;
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        let composer_handle =
            cx.update(|_window, app| chat.read(app).composer.clone().unwrap().focus_handle(app));
        cx.update(|window, app| window.focus(&composer_handle, app));

        cx.simulate_keystrokes("secondary-p");
        assert!(cx.update(|_window, app| { chat.read(app).popup.is_open(&ChatPopup::Project) }));
        assert_ne!(
            cx.update(|window, app| window.focused(app)),
            Some(composer_handle.clone()),
            "the open menu must hold the focus, or the arrows type instead"
        );

        // Scratch and Choose folder come before recent roots.
        let highlighted = |cx: &mut gpui::VisualTestContext| {
            cx.update(|_window, app| chat.read(app).popup.highlighted().cloned())
        };
        let root = |name: &str| {
            Some(gpui::ElementId::from(SharedString::from(format!(
                "root-{}",
                absolute_fixture_root(name)
            ))))
        };
        cx.simulate_keystrokes("down");
        assert_eq!(highlighted(cx), Some(gpui::ElementId::from("root-scratch")));
        cx.simulate_keystrokes("down");
        assert_eq!(highlighted(cx), Some(gpui::ElementId::from("root-choose")));
        cx.simulate_keystrokes("down down");
        assert_eq!(highlighted(cx), root("two"));
        cx.simulate_keystrokes("down");
        assert_eq!(highlighted(cx), Some(gpui::ElementId::from("root-scratch")));
        cx.simulate_keystrokes("up");
        assert_eq!(highlighted(cx), root("two"));

        // Enter on a recent root asks for the switch and closes the menu;
        // the composer takes the typing back.
        cx.simulate_keystrokes("up");
        assert_eq!(highlighted(cx), root("one"));
        cx.simulate_keystrokes("enter");
        assert!(!cx.update(|_window, app| { chat.read(app).popup.is_open(&ChatPopup::Project) }));
        assert_eq!(
            cx.update(|window, app| window.focused(app)),
            Some(composer_handle),
            "closing the menu must hand the focus back"
        );

        // Application Vim adds its own context to the focused menu, so its
        // j/k aliases are live without disturbing the legacy arrow bindings.
        chat.update(cx, |this, cx| this.set_application_vim_enabled(true, cx));
        cx.simulate_keystrokes("secondary-p");
        assert!(cx.update(|_window, app| { chat.read(app).popup.is_open(&ChatPopup::Project) }));
        cx.simulate_keystrokes("j j j j");
        assert_eq!(highlighted(cx), root("two"));
        cx.simulate_keystrokes("k");
        assert_eq!(highlighted(cx), root("one"));
    }

    /// The open composer menu (model picker and friends) floats above the
    /// chip row as an overlay overlaying the composer contents. Regression
    /// test: an anchor beyond the chip row would push the panel down into
    /// the chips, and a menu that dropped out of the stack would hide
    /// under them.
    #[gpui::test]
    fn test_composer_menu_floats_above_the_composer(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_reduce_motion(true));
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // A column, as in the app, so the chat fills the window and
                // the composer sits at its foot with room above for the
                // model panel.
                div()
                    .w(px(1200.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.chat.clone())
            }
        }

        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.replace_timeline(vec![user_item("u1", "hello")]);
            chat.models = vec!["voxtral-small-24b".to_string()];
            chat.popup.open(ChatPopup::Model, cx);
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        let menu = cx
            .debug_bounds("model-menu")
            .expect("the models menu renders while it is open");
        let chips = cx
            .debug_bounds("composer-chips")
            .expect("the composer chip row renders");
        assert!(
            menu.size.width > px(0.) && menu.size.height > px(0.),
            "the menu overlay must lay out with real bounds, got {menu:?}"
        );
        assert!(
            menu.bottom() <= chips.top(),
            "the composer menu must sit above the chip row \
             (menu {menu:?}, chips {chips:?})"
        );
    }

    /// Tool-card and thinking-row summaries must claim their row's width
    /// before any ellipsis: the title grows to fill the row (`flex_1` +
    /// `min_w_0`) and truncates at its end, never collapsing to its
    /// longest word while the row sits empty.
    #[gpui::test]
    fn test_tool_summary_title_fills_the_row(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // Same shape as the production root: a definite-size
                // flex column, so the transcript column stretches.
                div()
                    .w(px(1200.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.chat.clone())
            }
        }

        let summary = "Searched the whole repository for existing middle-truncation \
                       helpers and found none of them anywhere in the tree at all";
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.replace_timeline(vec![
                AgentTimelineItem {
                    status: Some("running".to_string()),
                    title: Some("Terminal: cargo test".to_string()),
                    output: Some(serde_json::json!({"structuredContent": {"shellExecution": {
                        "cwd": "/fixture/worktree",
                        "elapsedSeconds": 65,
                        "outputIdleSeconds": 60,
                        "timeoutSeconds": 120,
                    }}})),
                    ..item("tool-1", "tool", None)
                },
                AgentTimelineItem {
                    role: Some("thought".to_string()),
                    title: Some("Thinking".to_string()),
                    text: Some("long reasoning text".to_string()),
                    status: Some("completed".to_string()),
                    ..item("think-1", "thinking", None)
                },
            ]);
            chat.tool_summaries
                .insert("tool-1".to_string(), SharedString::from(summary));
            chat.tool_summaries
                .insert("think-1".to_string(), SharedString::from(summary));
            // The rows under test are the turn's steps: show them.
            chat.toggle_chunk("tool-1", cx);
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        let card = cx.debug_bounds("tool-card").expect("the tool card renders");
        assert!(
            cx.debug_bounds("shell-execution-status").is_none(),
            "a running shell card keeps a fixed height while progress arrives"
        );
        let tool_title = cx
            .debug_bounds("tool-title")
            .expect("the tool card title renders");
        let thinking_title = cx
            .debug_bounds("thinking-title")
            .expect("the thinking row title renders");

        assert!(
            tool_title.size.width > card.size.width * 0.75,
            "a summary too long for the row must claim the row's width \
             before truncating (title {tool_title:?}, card {card:?})"
        );
        assert!(
            thinking_title.size.width > card.size.width * 0.75,
            "a thinking summary too long for its row must claim the row's \
             width before truncating (title {thinking_title:?}, card {card:?})"
        );
    }

    #[gpui::test]
    fn test_collapsed_chunk_shows_a_summary_without_hiding_outcomes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                // Match the production root's definite-size flex column.
                div()
                    .w_full()
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.chat.clone())
            }
        }
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.tool_details = false;
            chat.active_runs
                .insert("s1".to_string(), "run-1".to_string());
            chat.replace_timeline(vec![
                user_item("u1", "Inspect the headers"),
                AgentTimelineItem {
                    status: Some("running".to_string()),
                    input: Some(serde_json::json!({"command": "cargo test"})),
                    ..item("call", "tool", None)
                },
                item("thought", "thinking", Some("The next step is clear")),
            ]);
            chat.tool_summaries.insert(
                "call".to_string(),
                SharedString::from("Runs the complete test suite"),
            );
            chat.tool_summaries.insert(
                "thought".to_string(),
                SharedString::from(
                    "Chooses the latest useful activity summary and truncates it neatly inside the folded header",
                ),
            );
            chat.rebuild_turns();
            chat
        });
        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        cx.run_until_parked();

        let toggle = cx
            .debug_bounds("activity-chunk-call")
            .expect("the collapsed disclosure renders");
        let summary = cx
            .debug_bounds("activity-summary-call")
            .expect("the latest thinking summary replaces running");
        assert!(cx.debug_bounds("activity-status-call").is_none());
        assert!(cx.debug_bounds("tool-title").is_none());
        assert!(summary.size.height < toggle.size.height);
        assert!(summary.origin.x >= toggle.origin.x);
        assert!(
            summary.right() <= toggle.right(),
            "summary {summary:?} exceeds disclosure {toggle:?}"
        );

        chat.update(cx, |chat, cx| {
            chat.apply_incoming_item(
                "s1",
                AgentTimelineItem {
                    status: Some("failed".to_string()),
                    ..item("call", "tool", None)
                },
                cx,
            );
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-summary-call").is_some());
        assert!(
            cx.debug_bounds("activity-status-call").is_some(),
            "a real failure is not hidden by the summary"
        );

        cx.simulate_resize(gpui::size(px(640.), px(800.)));
        cx.run_until_parked();
        let narrow_toggle = cx.debug_bounds("activity-chunk-call").unwrap();
        let narrow_summary = cx.debug_bounds("activity-summary-call").unwrap();
        let narrow_status = cx.debug_bounds("activity-status-call").unwrap();
        assert_eq!(narrow_toggle.size.height, px(32.));
        assert!(narrow_summary.size.width > px(0.));
        assert!(narrow_summary.size.height < narrow_toggle.size.height);
        assert!(narrow_summary.right() <= narrow_status.origin.x);
        assert!(narrow_status.right() <= narrow_toggle.right());

        press(cx, "activity-chunk-call");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("activity-summary-call").is_none(),
            "expanded chunks keep their per-step headers"
        );
        assert!(cx.debug_bounds("tool-title").is_some());
        assert!(cx.debug_bounds("thinking-title").is_some());
    }

    #[gpui::test]
    fn test_new_activity_row_accepts_an_existing_summary(cx: &mut TestAppContext) {
        let screen = screen(cx);
        screen.update(cx, |this, _cx| {
            this.summaries_enabled = false;
            this.tool_summaries.insert(
                "new-thought".to_string(),
                SharedString::from("Already known"),
            );
            this.apply_timeline_item("s1", item("new-thought", "thinking", Some("Reasoning")));
            assert_eq!(
                this.turns.chunk(0).unwrap().latest_summary().as_deref(),
                Some("Already known")
            );
        });
    }

    /// A step says what it acted on beside its title, an edit also what it
    /// changed, and the steps' nodes sit under the mark on the turn's line.
    #[gpui::test]
    fn test_a_step_shows_what_it_acted_on_and_what_it_changed(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        struct ChatHost {
            chat: Entity<ChatScreen>,
        }
        impl Render for ChatHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(1200.))
                    .h(px(800.))
                    .flex()
                    .flex_col()
                    .child(self.chat.clone())
            }
        }

        let call = |id: &str, name: &str, acts_on: &str| AgentTimelineItem {
            label: Some(maple_agent::agent::AgentTimelineLabel {
                kind: "tool".to_string(),
                name: Some(name.to_string()),
                detail: Some(acts_on.to_string()),
            }),
            status: Some("completed".to_string()),
            ..item(id, "tool", None)
        };
        let chat = cx.new(|cx| {
            let _guard = SETTINGS_LOCK.lock();
            let backend = std::sync::Arc::new(
                crate::backend::AgentBackend::for_test(
                    "http://127.0.0.1:9".to_string(),
                    String::new(),
                )
                .expect("backend"),
            );
            crate::desktop::register_key_bindings(cx);
            let mut chat = ChatScreen::new_without_start(backend, "user".to_string(), cx);
            chat.selected_session = Some("s1".to_string());
            chat.booting = false;
            chat.replace_timeline(vec![
                user_item("u1", "Cap the wait"),
                call("run", "bash", "cargo test -p net retry"),
                AgentTimelineItem {
                    input: Some(serde_json::json!({
                        "path": "src/net/retry.rs",
                        "edits": [{
                            "oldText": "loop {",
                            "newText": "let deadline = now + MAX;\nloop {",
                        }],
                    })),
                    ..call("edit", "edit", "src/net/retry.rs")
                },
            ]);
            chat.toggle_chunk("run", cx);
            chat
        });

        let (_host, cx) = cx.add_window_view(|_window, _cx| ChatHost { chat: chat.clone() });
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));

        // The edit is the last step drawn, so these are its parts.
        let title = cx.debug_bounds("tool-title").expect("the step's title");
        let chip = cx
            .debug_bounds("step-chip")
            .expect("the path the edit acts on");
        let changed = cx
            .debug_bounds("step-changed")
            .expect("the lines the edit changed");
        assert!(
            title.right() <= chip.left() && chip.right() <= changed.left(),
            "the title, what it acts on and what it changed read in that order: \
             {title:?}, {chip:?}, {changed:?}"
        );
        assert!(
            (chip.center().y - title.center().y).abs() <= px(1.)
                && (changed.center().y - title.center().y).abs() <= px(1.),
            "on one line: {title:?}, {chip:?}, {changed:?}"
        );
        let node = cx.debug_bounds("step-node").expect("the step's node");
        let mark = cx
            .debug_bounds("turn-mark")
            .expect("the mark on the turn's line");
        assert!(
            (node.center().x - mark.center().x).abs() <= px(1.),
            "the nodes sit under the mark: {node:?}, {mark:?}"
        );
    }

    #[gpui::test]
    fn out_of_usage_offers_billing_from_the_composer_until_a_later_turn(cx: &mut TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        use maple_agent::agent::USAGE_LIMIT_MESSAGE;

        let out_of_usage = vec![
            user_item("user-1", "test"),
            item("usage-1", "error", Some(USAGE_LIMIT_MESSAGE)),
        ];
        let (chat, cx) = chat_window(cx, {
            let timeline = out_of_usage.clone();
            move |chat, _cx| chat.replace_timeline(timeline)
        });
        let opened = Rc::new(Cell::new(0));
        let observed = opened.clone();
        let _subscription = cx.update(|_, app| {
            app.subscribe(
                &chat,
                move |_, request: &crate::ui::settings::OpenSettingsSection, _| {
                    assert!(matches!(request.0, crate::ui::settings::Section::Billing));
                    observed.set(observed.get() + 1);
                },
            )
        });
        press(cx, "composer-open-billing");
        cx.run_until_parked();
        assert_eq!(opened.get(), 1);
        // The transcript keeps the turn as its one-line marker row.
        assert!(cx.debug_bounds("timeline-row-usage-1").is_some());

        let offered = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            cx.debug_bounds("composer-open-billing").is_some()
        };

        // A message sent since, or a next turn that failed for another
        // reason, takes the offer away; the transcript keeps the history.
        let retried = [user_item("user-2", "try again")];
        let failed_otherwise = [
            user_item("user-2", "try again"),
            item(
                "other-1",
                "error",
                Some("Maple rejected the inference request (status 403)"),
            ),
        ];
        for later in [&retried[..], &failed_otherwise[..]] {
            let mut timeline = out_of_usage.clone();
            timeline.extend_from_slice(later);
            chat.update(cx, |chat, cx| {
                chat.replace_timeline(timeline);
                cx.notify();
            });
            assert!(!offered(cx));
        }

        // The refusal usually arrives live as the run ends, labelled by the
        // runtime rather than matched by its text.
        let labelled: AgentTimelineItem = serde_json::from_value(serde_json::json!({
            "id": "usage-2", "itemType": "error", "createdMs": 1, "merge": "replace",
            "text": "opaque retained diagnostic", "label": {"kind": "error-usage"}
        }))
        .unwrap();
        chat.update(cx, |chat, cx| {
            chat.replace_timeline(vec![user_item("user-1", "test")]);
            chat.apply_incoming_item("s1", labelled, cx);
            cx.notify();
        });
        assert!(offered(cx));

        // Nor while a run is active, or while the next message is on its way.
        chat.update(cx, |chat, cx| {
            chat.selected_session = Some("s1".into());
            chat.active_runs.insert("s1".into(), "r1".into());
            cx.notify();
        });
        assert!(!offered(cx));
        chat.update(cx, |chat, cx| {
            chat.active_runs.clear();
            chat.sending_previews.insert(
                "send-1".into(),
                sending::SendPreview::new(Some("s1".into()), "try again", &[])
                    .capture_timeline(&chat.timeline),
            );
            cx.notify();
        });
        assert!(!offered(cx));
        chat.update(cx, |chat, cx| {
            chat.sending_previews.clear();
            cx.notify();
        });
        assert!(offered(cx));

        // A window that does not hold the tail cannot tell what came last:
        // live rows past its budget, or a page back into history.
        chat.update(cx, |chat, cx| {
            chat.pages.snapshot_partial = true;
            cx.notify();
        });
        assert!(!offered(cx));
        chat.update(cx, |chat, cx| {
            chat.pages.snapshot_partial = false;
            chat.pages.after = true;
            cx.notify();
        });
        assert!(!offered(cx));
        chat.update(cx, |chat, cx| {
            chat.pages.after = false;
            chat.pages.note_missed_live(100);
            cx.notify();
        });
        assert!(!offered(cx));
        chat.update(cx, |chat, cx| {
            chat.pages.reset_live_recovery();
            cx.notify();
        });
        assert!(offered(cx));
    }

    #[gpui::test]
    fn extra_credits_show_in_the_menu_and_dismiss_the_usage_offer(cx: &mut TestAppContext) {
        use maple_agent::agent::USAGE_LIMIT_MESSAGE;

        let (chat, cx) = chat_window(cx, |chat, _cx| {
            chat.replace_timeline(vec![
                user_item("user-1", "test"),
                item("usage-1", "error", Some(USAGE_LIMIT_MESSAGE)),
            ])
        });
        let plan = |percent_used, credit_balance| crate::billing::PlanUsage {
            product_name: Some("Max".into()),
            reset_at: None,
            plan_label: "Max Plan".into(),
            percent_used,
            resets_label: "Monthly".into(),
            credit_balance,
        };
        // (plan, Billing offered, credits row in the menu)
        let cases = [
            // Unknown usage: the stop stands as the runtime reported it.
            (None, true, false),
            // Allowance used up, no credits: still out of usage.
            (Some(plan(100, Some(0))), true, false),
            // Used up with credits (bought since the stop): they extend the
            // plan, so the Billing offer goes away.
            (Some(plan(100, Some(984_534))), false, true),
            // Allowance left with credits waiting: the reading does not say
            // credits are in use, so the stop keeps its offer; the menu
            // still lists them.
            (Some(plan(40, Some(984_534))), true, true),
        ];
        for (plan, billing, credits_row) in cases {
            chat.update(cx, |chat, cx| {
                chat.sidebar_plan = plan.clone();
                cx.notify();
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert_eq!(
                cx.debug_bounds("composer-open-billing").is_some(),
                billing,
                "{plan:?}"
            );
            press(cx, "open-settings");
            assert_eq!(
                cx.debug_bounds("settings-usage-credits").is_some(),
                credits_row,
                "{plan:?}"
            );
            press(cx, "settings-menu-usage");
            assert!(cx.debug_bounds("settings-menu").is_none());
        }

        // The transcript keeps the earlier refusal.
        assert!(cx.debug_bounds("timeline-row-usage-1").is_some());

        // A refusal that arrives while the reading already says credits
        // extend the plan means they did not pay: the offer comes back.
        let refused: AgentTimelineItem = serde_json::from_value(serde_json::json!({
            "id": "usage-2", "itemType": "error", "createdMs": 2, "merge": "replace",
            "text": USAGE_LIMIT_MESSAGE, "label": {"kind": "error-usage"}
        }))
        .unwrap();
        chat.update(cx, |chat, cx| {
            chat.sidebar_plan = Some(plan(100, Some(984_534)));
            chat.replace_timeline(vec![user_item("user-1", "test")]);
            chat.apply_incoming_item("s1", refused, cx);
            cx.notify();
        });
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(cx.debug_bounds("composer-open-billing").is_some());
    }

    #[gpui::test]
    fn returning_to_the_chat_rereads_the_plan_at_most_every_thirty_seconds(
        cx: &mut TestAppContext,
    ) {
        let (chat, cx) = chat_window(cx, |_, _| {});
        let requests =
            |cx: &mut gpui::VisualTestContext| chat.update(cx, |chat, _| chat.plan_generation);
        let come_back = |cx: &mut gpui::VisualTestContext| {
            chat.update(cx, |chat, cx| {
                chat.set_visible(false, cx);
                chat.set_visible(true, cx);
            });
        };
        // Before the first reading there is nothing to refresh.
        come_back(cx);
        assert_eq!(requests(cx), 0);
        // A reading under thirty seconds old is kept.
        chat.update(cx, |chat, _| {
            chat.plan_requested_at = Some(std::time::Instant::now());
        });
        come_back(cx);
        assert_eq!(requests(cx), 0);
        // An older one is asked for again, once.
        chat.update(cx, |chat, _| {
            chat.plan_requested_at =
                std::time::Instant::now().checked_sub(std::time::Duration::from_secs(31));
        });
        come_back(cx);
        assert_eq!(requests(cx), 1);
        come_back(cx);
        assert_eq!(requests(cx), 1);
    }

    #[gpui::test]
    fn update_controls_route_by_state_without_opening_settings(cx: &mut TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;
        let (chat, cx) = chat_window(cx, |_, _| {});
        let actions = Rc::new(RefCell::new(Vec::new()));
        let sections = Rc::new(RefCell::new(Vec::new()));
        let (action_log, section_log) = (actions.clone(), sections.clone());
        let _actions = cx.update(|_, app| {
            app.subscribe(
                &chat,
                move |_, request: &crate::update::UpdateRequested, _| {
                    action_log.borrow_mut().push(request.0);
                },
            )
        });
        let _sections = cx.update(|_, app| {
            app.subscribe(&chat, move |_, request: &OpenSettingsSection, _| {
                section_log.borrow_mut().push(request.0);
            })
        });
        let set = |cx: &mut gpui::VisualTestContext, state, show_banner| {
            chat.update(cx, |chat, cx| {
                chat.set_update(
                    crate::update::Snapshot {
                        state,
                        label: "v0.0.14 is ready to install".into(),
                        version: Some("0.0.14".into()),
                        remote_candidate: None,
                        primary: Some(crate::update::UpdateAction::Restart),
                        primary_label: "Restart to Update",
                        manual_download_url: None,
                        show_banner,
                    },
                    cx,
                )
            });
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };

        assert!(cx.debug_bounds("settings-update").is_none());
        press(cx, "open-settings");
        assert!(cx.debug_bounds("settings-menu-update").is_none());
        press(cx, "open-settings");

        set(cx, crate::update::State::Ready, true);
        let badge = cx.debug_bounds("settings-update").expect("update button");
        let settings = cx.debug_bounds("open-settings").expect("settings button");
        // Separate hit targets prevent a restart click from toggling Settings.
        assert!(badge.left() >= settings.right());
        assert_eq!(badge.center().y, settings.center().y);
        press(cx, "settings-update");
        assert!(cx.debug_bounds("settings-menu").is_none());
        assert_eq!(*actions.borrow(), [crate::update::UpdateAction::Restart]);

        press(cx, "settings-pointer-extension");
        assert!(
            cx.debug_bounds("settings-menu-update").unwrap().bottom()
                < cx.debug_bounds("settings-menu-usage").unwrap().top()
        );
        press(cx, "settings-pointer-extension");
        assert!(cx.debug_bounds("settings-menu").is_none());
        assert_eq!(actions.borrow().len(), 1);
        press(cx, "open-settings");
        press(cx, "settings-menu-update");
        assert!(cx.debug_bounds("settings-menu").is_none());
        assert_eq!(*actions.borrow(), [crate::update::UpdateAction::Restart; 2]);

        // The direct action still works while the menu is already open.
        press(cx, "open-settings");
        press(cx, "settings-update");
        assert!(cx.debug_bounds("settings-menu").is_none());
        assert_eq!(*actions.borrow(), [crate::update::UpdateAction::Restart; 3]);

        for state in [
            crate::update::State::Available,
            crate::update::State::RestartRequired,
        ] {
            set(cx, state, true);
            press(cx, "settings-update");
            assert!(cx.debug_bounds("settings-menu").is_none());
            press(cx, "open-settings");
            press(cx, "settings-menu-update");
        }
        assert_eq!(*sections.borrow(), [Section::About; 4]);
        assert_eq!(actions.borrow().len(), 3);

        // A failure has no one-click fix: its mark opens the menu, where
        // Retry checks again and leaves the menu open, and the header row
        // still leads to About.
        set(cx, crate::update::State::Error, true);
        press(cx, "settings-update");
        assert!(cx.debug_bounds("settings-menu").is_some());
        assert_eq!(sections.borrow().len(), 4);
        press(cx, "settings-menu-update-retry");
        assert_eq!(
            actions.borrow().last(),
            Some(&crate::update::UpdateAction::Check)
        );
        assert!(cx.debug_bounds("settings-menu").is_some());
        // While that check runs the header stays, without Retry.
        set(cx, crate::update::State::Checking, false);
        assert!(cx.debug_bounds("settings-menu-update").is_some());
        assert!(cx.debug_bounds("settings-menu-update-retry").is_none());
        set(cx, crate::update::State::Error, true);
        press(cx, "settings-menu-update");
        assert!(cx.debug_bounds("settings-menu").is_none());
        assert_eq!(*sections.borrow(), [Section::About; 5]);
        assert_eq!(actions.borrow().len(), 4);

        // "Later" in About hides both entry points until the next release.
        set(cx, crate::update::State::Ready, false);
        assert!(cx.debug_bounds("settings-update").is_none());
        press(cx, "open-settings");
        assert!(cx.debug_bounds("settings-menu-update").is_none());
        cx.simulate_keystrokes("escape");
        set(cx, crate::update::State::Ready, true);

        let composer = cx.update(|_, app| chat.read(app).composer.clone().unwrap());
        let composer_focus = cx.update(|_, app| composer.read(app).focus_handle(app));
        cx.update(|_, app| app.set_reduce_motion(true));
        for collapsed in [false, true] {
            chat.update(cx, |chat, cx| chat.set_sidebar_collapsed(collapsed, cx));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            if collapsed {
                let badge = cx.debug_bounds("settings-update").expect("rail update");
                let settings = cx.debug_bounds("open-settings").expect("rail settings");
                assert!(badge.bottom() <= settings.top());
                assert_eq!(badge.center().x, settings.center().x);
            }
            for key in ["enter", "space"] {
                composer.update(cx, |input, cx| input.set_text("Unsent draft", cx));
                cx.update(|window, app| window.focus(&composer_focus, app));
                let update_tab_index = if collapsed { 6 } else { 7 };
                for _ in 0..12 {
                    cx.simulate_keystrokes("tab");
                    if cx.update(|window, app| {
                        window
                            .focused(app)
                            .is_some_and(|focus| focus.tab_index == update_tab_index)
                    }) {
                        break;
                    }
                }
                assert_eq!(
                    cx.update(|window, app| window.focused(app).unwrap().tab_index),
                    update_tab_index
                );
                let before = actions.borrow().len();
                cx.simulate_keystrokes(key);
                cx.update(|window, app| {
                    window.dispatch_event(
                        gpui::PlatformInput::KeyUp(gpui::KeyUpEvent {
                            keystroke: gpui::Keystroke::parse(key).unwrap(),
                        }),
                        app,
                    );
                });
                cx.run_until_parked();
                assert_eq!(actions.borrow().len(), before + 1);
                assert_eq!(
                    actions.borrow().last(),
                    Some(&crate::update::UpdateAction::Restart)
                );
                assert!(cx.debug_bounds("settings-menu").is_none());
                assert_eq!(composer.update(cx, |input, _| input.text()), "Unsent draft");
            }
        }
    }

    #[gpui::test]
    fn local_error_text_switches_locale_without_mutating_raw_rows_or_receipts(
        cx: &mut TestAppContext,
    ) {
        use crate::host::receipts::Outcome;
        use crate::ui::i18n::{TestLocalizationGuard, apply_preference};
        let _locale = TestLocalizationGuard::enable();
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            chat.selected_session = Some("s1".into());
            let composer = cx.new(|cx| TextInput::new("Message", cx));
            composer.update(cx, |input, cx| input.set_text("newer draft", cx));
            chat.composer = Some(composer);
            chat.host_recovery.unavailable = true;
            chat.finish_send(
                "failure".into(),
                UnresolvedSend {
                    backend: chat.backend.clone(),
                    outcome: None,
                    session: "s1".into(),
                    text: "original draft".into(),
                    attachments: vec![],
                    from_composer: true,
                },
                Err(crate::backend::HostFailure::new(
                    "host-disconnected",
                    "untouched host diagnostic",
                )
                .into()),
                cx,
            );
            let item = chat.timeline.last().unwrap().clone();
            let raw_row = serde_json::to_value(&item).unwrap();
            let receipt = Some(Outcome::Finished(Err("untouched host diagnostic".into())));
            for locale in ["en", "es", "en"] {
                apply_preference(Some(locale));
                chat.refresh_locale(cx);
                let (title, body) =
                    transcript::error_presentation(&item, &chat.local_error_text, &chat.messages);
                assert_eq!(
                    title.unwrap(),
                    crate::ui::i18n::tr("chat-send-failed-heading")
                );
                assert_eq!(
                    body.unwrap(),
                    crate::ui::i18n::tr("runtime-error-host-disconnected")
                );
                assert_eq!(
                    serde_json::to_value(chat.timeline.last().unwrap()).unwrap(),
                    raw_row
                );
                assert_eq!(chat.unresolved_sends["failure"].outcome, receipt);
                assert_eq!(chat.composer_text(cx).as_deref(), Some("newer draft"));
            }
            let mut replacement = item.clone();
            replacement.text = Some("replacement raw content".into());
            chat.apply_timeline_item("s1", replacement);
            assert!(!chat.local_error_text.contains_key(&item.id));
            assert_eq!(
                transcript::error_presentation(
                    &chat.timeline[0],
                    &chat.local_error_text,
                    &chat.messages
                )
                .1
                .unwrap()
                .as_ref(),
                "replacement raw content"
            );
            chat.push_local_error("Send failed", "raw", UiText::key("chat-task-cancelled"), cx);
            assert_eq!(chat.local_error_text.len(), 1);
            for index in 0..2000 {
                chat.timeline
                    .push(user_item(&format!("evict-{index}"), "user content"));
            }
            chat.bound_transcript_window(true);
            chat.rebuild_window(None);
            assert!(
                chat.local_error_text.is_empty(),
                "eviction drops semantic state"
            );
            chat.push_local_error("Send failed", "raw", UiText::key("chat-task-cancelled"), cx);
            assert_eq!(chat.local_error_text.len(), 1);
            chat.set_active_session(
                summary("other", "Another task"),
                Vec::new(),
                HashMap::new(),
                cx,
            );
            assert!(
                chat.local_error_text.is_empty(),
                "task replacement drops semantic state"
            );
            assert_eq!(chat.unresolved_sends["failure"].outcome, receipt);
        });
    }

    #[gpui::test]
    fn typed_send_failures_preserve_receipt_authority_and_task_fences(cx: &mut TestAppContext) {
        use crate::host::receipts::Outcome;
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let composer = cx.new(|cx| TextInput::new("Message", cx));
            chat.composer = Some(composer.clone());
            chat.host_recovery.unavailable = true;
            for selected in ["s1", "other"] {
                for kind in 0..4 {
                    chat.unresolved_sends.clear();
                    chat.selected_session = Some(selected.into());
                    chat.replace_timeline(Vec::new());
                    chat.awaiting_first_token = true;
                    composer.update(cx, |input, cx| input.set_text("newer draft", cx));
                    let (failure, diagnostic) = match kind {
                        0 => (
                            UiFailure::from(crate::backend::HostFailure::new(
                                "host-disconnected",
                                "original host diagnostic",
                            )),
                            Some("original host diagnostic"),
                        ),
                        1 => (
                            UiFailure::Local(
                                "chat-upload-cancelled-unsent",
                                "Upload cancelled. No message was sent.",
                            ),
                            Some("Upload cancelled. No message was sent."),
                        ),
                        2 => (UiFailure::Cancelled("chat-agent-task-cancelled"), None),
                        _ => (
                            UiFailure::Local(
                                "chat-upload-preparing",
                                "Attachment is still being prepared",
                            )
                            .with_context(
                                "chat-upload-confirm-failed",
                                vec![],
                                None,
                            ),
                            None,
                        ),
                    };
                    chat.finish_send(
                        "typed-send".into(),
                        UnresolvedSend {
                            backend: chat.backend.clone(),
                            outcome: None,
                            session: "s1".into(),
                            text: "original draft".into(),
                            attachments: vec![],
                            from_composer: true,
                        },
                        Err(failure),
                        cx,
                    );
                    let send = &chat.unresolved_sends["typed-send"];
                    assert_eq!(send.session, "s1");
                    assert_eq!(send.text, "original draft");
                    assert_eq!(
                        send.outcome,
                        diagnostic.map(|raw| Outcome::Finished(Err(raw.into())))
                    );
                    assert_eq!(send.awaiting_receipt(), diagnostic.is_none());
                    assert_eq!(composer.read(cx).text_ref(), "newer draft");
                    assert!(chat.active_runs.is_empty());
                    if selected == "other" {
                        assert!(
                            chat.timeline.is_empty(),
                            "failure must not enter the newly selected task"
                        );
                        assert!(chat.awaiting_first_token);
                    } else {
                        assert!(!chat.awaiting_first_token);
                        assert_eq!(chat.timeline.len(), usize::from(diagnostic.is_some()));
                    }
                    if diagnostic.is_none() {
                        assert_eq!(
                            chat.notice.as_ref().unwrap(),
                            &UiText::key("chat-send-uncertain")
                        );
                    } else {
                        assert_eq!(
                            chat.notice.as_ref().unwrap(),
                            &UiText::key("chat-send-failed-retained")
                        );
                    }
                }
            }
        });
    }

    #[gpui::test]
    fn receipt_completion_uncertainty_never_restores_or_replays_the_original_draft(
        cx: &mut TestAppContext,
    ) {
        use crate::host::receipts::Outcome;
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let composer = cx.new(|cx| TextInput::new("Message", cx));
            chat.composer = Some(composer.clone());
            chat.selected_session = Some("s1".into());
            // Receipt transport is covered by host's native IPC regression.
            // Keep this presentation check deterministic without a live query.
            chat.host_recovery.unavailable = true;
            for draft in ["", "a newer draft"] {
                composer.update(cx, |input, cx| input.set_text(draft, cx));
                let id = uuid::Uuid::new_v4().to_string();
                chat.finish_send(id.clone(), UnresolvedSend {
                    backend: chat.backend.clone(),
                    outcome: None,
                    session: "s1".into(),
                    text: "already admitted original message".into(),
                    from_composer: true,
                    attachments: vec![DraftAttachment::for_test(50, "image.png", true)],
                }, Err(format!("Send outcome unknown ({id}). Reload this task before sending again; it may already be running.").into()), cx);
                assert_eq!(composer.read(cx).text_ref(), draft);
                assert!(chat.draft_attachments.is_empty());
                assert_eq!(chat.unresolved_sends[&id].attachments.len(), 1);
                assert!(chat.unresolved_sends[&id].attachments[0].staged.as_ref().unwrap().path.exists());
                assert!(chat.unresolved_sends[&id].awaiting_receipt());
                chat.apply_send_receipt(&id, Some(Outcome::Pending), cx);
                assert_eq!(composer.read(cx).text_ref(), draft);
                assert!(chat.draft_attachments.is_empty());
                assert!(chat.unresolved_sends[&id].awaiting_receipt());
                chat.apply_send_receipt(&id, Some(Outcome::Finished(Ok(serde_json::json!("accepted-run")))), cx);
                assert_eq!(composer.read(cx).text_ref(), draft);
                assert!(chat.draft_attachments.is_empty());
                assert!(!chat.unresolved_sends.contains_key(&id));
            }
        });
    }

    #[gpui::test]
    fn deleting_a_task_cancels_its_pending_upload_and_discards_send_recovery(
        cx: &mut TestAppContext,
    ) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let drafts = vec![DraftAttachment::for_test(1, "report.zip", true)];
            let (fence, progress) = this.begin_uploads("pending", "s1", &drafts, None, cx);
            drop(progress);
            this.sending_previews.insert(
                "pending".into(),
                sending::SendPreview::new(Some("s1".into()), "read this", &drafts),
            );
            this.unresolved_sends.insert(
                "uncertain".into(),
                UnresolvedSend {
                    backend: this.backend.clone(),
                    outcome: None,
                    session: "s1".into(),
                    text: "older".into(),
                    attachments: drafts,
                    from_composer: true,
                },
            );
            this.remove_session("s1", cx);
            assert!(fence.cancelled());
            assert!(this.attachment_uploads.is_empty());
            assert!(this.unresolved_sends.is_empty());
            assert!(this.discarded_sends.contains("pending"));
        });
    }

    #[gpui::test]
    fn view_teardown_cancels_upload_permission_before_a_detached_import_can_send(
        cx: &mut TestAppContext,
    ) {
        let chat = screen(cx);
        chat.update(cx, |this, cx| {
            let drafts = vec![DraftAttachment::for_test(1, "report.zip", true)];
            let (fence, progress) = this.begin_uploads("pending", "s1", &drafts, None, cx);
            drop(progress);
            this.attachment_uploads.clear();
            assert!(fence.cancelled());
            assert!(!fence.hand_off());
        });
    }

    #[gpui::test]
    fn pending_receipts_keep_the_computer_that_received_the_send(cx: &mut TestAppContext) {
        let chat = screen(cx);
        chat.update(cx, |this, _| {
            let origin = Arc::new(AgentBackend::for_remote_test("execution-a").unwrap());
            this.unresolved_sends.insert(
                "original".into(),
                UnresolvedSend {
                    backend: origin.clone(),
                    outcome: None,
                    session: "task-a".into(),
                    text: "keep".into(),
                    attachments: vec![],
                    from_composer: true,
                },
            );
            this.backend = Arc::new(AgentBackend::for_remote_test("execution-b").unwrap());
            let queries = this.pending_receipt_queries();
            assert_eq!(queries.len(), 1);
            assert_eq!(queries[0].id, "original");
            assert!(Arc::ptr_eq(&queries[0].backend, &origin));
            assert_eq!(queries[0].backend.remote_host(), Some("execution-a"));
        });
    }

    #[gpui::test]
    fn uncertain_send_keeps_attachments_and_does_not_overwrite_another_draft(
        cx: &mut TestAppContext,
    ) {
        use crate::host::receipts::Outcome;
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let composer = cx.new(|cx| TextInput::new("Message", cx));
            composer.update(cx, |input, cx| input.set_text("new draft", cx));
            chat.composer = Some(composer.clone());
            chat.unresolved_sends.insert(
                "send-original".into(),
                UnresolvedSend {
                    backend: chat.backend.clone(),
                    outcome: None,
                    session: "s1".into(),
                    text: "original message".into(),
                    from_composer: true,
                    attachments: vec![DraftAttachment::for_test(50, "image.png", true)],
                },
            );
            chat.apply_send_receipt("send-original", None, cx);
            assert_eq!(chat.unresolved_sends["send-original"].attachments.len(), 1);
            chat.apply_send_receipt("send-original", Some(Outcome::Missing), cx);
            assert_eq!(composer.read(cx).text_ref(), "new draft");
            assert!(chat.unresolved_sends.contains_key("send-original"));
            composer.update(cx, |input, cx| input.clear(cx));
            chat.selected_session = Some("another-task".into());
            chat.apply_send_receipt("send-original", Some(Outcome::Missing), cx);
            assert!(composer.read(cx).text_ref().is_empty());
            chat.selected_session = Some("s1".into());
            chat.apply_send_receipt("send-original", Some(Outcome::Missing), cx);
            assert_eq!(composer.read(cx).text_ref(), "original message");
            assert_eq!(chat.draft_attachments[0].name, "image.png");
            assert!(chat.unresolved_sends.is_empty());
        });
    }
    #[gpui::test]
    fn failed_and_interrupted_sends_preserve_newer_text_and_release_the_send_gate(
        cx: &mut TestAppContext,
    ) {
        use crate::host::receipts::Outcome;
        let chat = screen(cx);
        chat.update(cx, |chat, cx| {
            let composer = cx.new(|cx| TextInput::new("Message", cx));
            chat.composer = Some(composer.clone());
            chat.selected_session = Some("s1".into());
            for outcome in [
                Outcome::Interrupted,
                Outcome::Finished(Err("Not admitted".into())),
            ] {
                composer.update(cx, |input, cx| input.set_text("newer draft", cx));
                chat.unresolved_sends.insert(
                    "original".into(),
                    UnresolvedSend {
                        backend: chat.backend.clone(),
                        outcome: None,
                        session: "s1".into(),
                        text: "original draft".into(),
                        attachments: vec![],
                        from_composer: true,
                    },
                );
                assert!(chat.unresolved_sends["original"].awaiting_receipt());
                chat.apply_send_receipt("original", Some(outcome.clone()), cx);
                assert_eq!(composer.read(cx).text_ref(), "newer draft");
                assert!(
                    !chat.unresolved_sends["original"].awaiting_receipt(),
                    "a settled receipt cannot block the next send"
                );
                if outcome == Outcome::Interrupted {
                    assert!(
                        chat.notice
                            .as_ref()
                            .unwrap()
                            .resolve()
                            .contains("may have taken effect")
                    );
                }
                composer.update(cx, |input, cx| input.clear(cx));
                chat.apply_send_receipt("original", Some(outcome), cx);
                assert_eq!(composer.read(cx).text_ref(), "original draft");
                assert!(chat.unresolved_sends.is_empty());
            }
        });
    }
    mod remote_draft_navigation_tests {
        use super::*;

        /// This also exercises opening a newly paired computer's Overview.
        #[gpui::test]
        fn opening_a_computer_catalog_does_not_open_its_latest_task(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.selected_session = None;
                this.project_root = Some(absolute_fixture_root("remote"));
                this.navigation_only = true;
                this.navigation_ready = false;
                this.host_recovery.events = Some(Vec::new());
                this.navigate(Destination::Overview, cx);
                assert!(this.pending_navigation.is_some());
                this.host_recovery.events = None;
                this.finish_navigation_bootstrap(cx);

                assert!(!this.navigation_only);
                assert!(this.draft);
                this.apply_session_list(
                    vec![summary_at(
                        "existing",
                        "Existing remote task",
                        this.project_root.as_deref().unwrap(),
                    )],
                    this.selection_generation,
                    cx,
                );
                assert!(this.selected_session.is_none());
                assert!(this.loading_session.is_none());
                assert!(this.timeline.is_empty());
                assert_eq!(
                    this.sessions.len(),
                    1,
                    "the sidebar still receives the task"
                );
            });
        }

        #[gpui::test]
        fn opening_task_does_not_send_into_the_previous_task(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.booting = false;
                this.loading_session = Some("next-task".into());
                this.send_text("must stay unsent".into(), cx);
                assert!(!this.send_pending());
                assert!(this.pending_first_send.is_none());
                assert!(this.unresolved_sends.is_empty());
                assert!(this.notice.is_none());
            });
        }

        #[gpui::test]
        fn workspace_new_task_preserves_sidebar_pages_on_repeated_clicks(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_ready = true;
                this.booting = false;
                this.project_root = Some(absolute_fixture_root("workspace"));
                let current = this.project_root.clone().unwrap();
                set_computer_snapshots(this, identical_path_project_catalog(), cx);
                let sidebar = this.sidebar.clone();
                let pages = sidebar.read(cx).navigation_page_state_for_test();
                assert!(pages.1 > 0);
                assert!(!pages.2);
                for _ in 0..3 {
                    this.navigate(Destination::DraftProject(current.clone()), cx);
                    assert!(this.draft);
                    assert!(
                        !this.root_selecting,
                        "the selected workspace needs no registration"
                    );
                    assert_eq!(
                        sidebar.read(cx).navigation_page_state_for_test(),
                        pages,
                        "new drafts must preserve all computer pages"
                    );
                }
                // A different workspace still waits for owner registration,
                // but its landing must not reload unrelated computer pages.
                this.root_selecting = false;
                let generation = this.selection_generation;
                this.land_project_selection(absolute_fixture_root("different"), generation, cx);
                assert_eq!(sidebar.read(cx).navigation_page_state_for_test(), pages);
                assert!(this.draft);
            });
        }

        #[gpui::test]
        fn recent_picker_return_to_parked_draft_records_use_without_reloading_sidebar(
            cx: &mut TestAppContext,
        ) {
            let backend = backend_with_mcp_servers(cx, "parked-recent-project", Vec::new());
            let parked = mcp_project("parked-recent-project");
            let other = mcp_project("newer-recent-project");
            let mut roots = register_test_project(&backend, &parked);
            roots.extend(register_test_project(&backend, &other));
            let old_use = roots[0].last_used_ms;
            let (chat, cx) = chat_window_in(cx, backend.clone(), |this, cx| {
                this.navigation_ready = true;
                this.selected_session = None;
                this.draft = true;
                this.project_root = Some(parked.clone());
                this.apply_recent_roots(roots, cx);
                this.composer.as_ref().unwrap().update(cx, |input, cx| {
                    input.set_text("Keep this unfinished prompt", cx);
                });
            });
            for destination in [
                Destination::DraftRecentProject(parked.clone()),
                Destination::RecentProject(parked.clone()),
            ] {
                register_test_project(&backend, &other);
                let owner = backend.clone();
                let before = await_backend_result(&backend, async move {
                    owner.recent_project_roots("user").await
                });
                assert_eq!(before[0].path, other);
                let pages = chat.update(cx, |this, cx| {
                    let pages = this.sidebar.read(cx).navigation_page_state_for_test();
                    this.navigate(destination, cx);
                    assert!(
                        this.root_selecting,
                        "an explicit recent choice reaches its owner"
                    );
                    pages
                });
                wait_until(&chat, cx, "parked project selected", |this| {
                    !this.root_selecting
                });
                chat.update(cx, |this, cx| {
                    assert!(this.draft);
                    assert!(this.selected_session.is_none());
                    assert_eq!(this.project_root.as_deref(), Some(parked.as_str()));
                    assert_eq!(
                        this.composer_text(cx).as_deref(),
                        Some("Keep this unfinished prompt")
                    );
                    assert_eq!(
                        this.sidebar.read(cx).navigation_page_state_for_test(),
                        pages
                    );
                });
                let owner = backend.clone();
                let recent = await_backend_result(&backend, async move {
                    owner.recent_project_roots("user").await
                });
                assert_eq!(recent[0].path, parked);
                assert!(recent[0].last_used_ms > old_use);
            }
        }

        #[gpui::test]
        fn warmed_catalog_activation_keeps_runtime_ready(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_only = true;
                this.navigation_ready = true;
                this.booting = false;
                this.selected_session = None;
                this.navigate(Destination::Overview, cx);
                assert!(!this.navigation_only);
                assert!(
                    !this.booting,
                    "first activation must not restart runtime setup"
                );
                assert!(this.draft);
                assert!(this.loading_session.is_none());
            });
        }

        #[gpui::test]
        fn recovering_catalog_reports_inline_loading_without_an_error(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_only = true;
                this.navigation_ready = false;
                this.host_recovery.unavailable = true;
                this.host_recovery.events = Some(Vec::new());
                let snapshot = this.computer_snapshot("Remote".into(), cx);
                assert!(snapshot.loading);
                assert!(snapshot.error.is_none());
                this.host_recovery.unavailable = false;
                this.host_recovery.events = None;
                this.navigation_ready = true;
                this.booting = true;
                assert!(this.computer_snapshot("Remote".into(), cx).loading);
                this.booting = false;
                assert!(!this.computer_snapshot("Remote".into(), cx).loading);
            });
        }

        /// A New Task selector click carries its meaning to a previously
        /// visited computer, even if that computer showed an existing task.
        #[gpui::test]
        fn draft_project_navigation_supersedes_a_cached_task(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_ready = true;
                this.project_root = Some(absolute_fixture_root("old"));
                this.navigate(
                    Destination::DraftProject(absolute_fixture_root("target")),
                    cx,
                );
                assert!(this.draft);
                assert!(this.selected_session.is_none());
                assert!(this.timeline.is_empty());

                // Runtime lists can land before and after project registration.
                this.apply_session_list(
                    vec![summary_at(
                        "old-task",
                        "Old task",
                        &absolute_fixture_root("old"),
                    )],
                    this.selection_generation,
                    cx,
                );
                assert!(this.loading_session.is_none());
                let generation = this.selection_generation;
                this.root_selecting = false;
                this.land_project_selection(absolute_fixture_root("target"), generation, cx);
                this.apply_session_list(
                    vec![summary_at(
                        "target-task",
                        "Target task",
                        &absolute_fixture_root("target"),
                    )],
                    this.selection_generation,
                    cx,
                );
                assert!(this.draft);
                assert!(this.selected_session.is_none());
                assert!(this.loading_session.is_none());
                assert_eq!(
                    this.project_root.as_deref(),
                    Some(absolute_fixture_root("target").as_str())
                );
            });
        }

        /// New Task clicked while a freshly opened computer still loads its
        /// catalog. The task created from that draft must show its reply.
        #[gpui::test]
        fn new_task_during_a_pending_catalog_still_shows_its_transcript(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.selected_session = None;
                this.project_root = Some(absolute_fixture_root("remote"));
                this.navigation_only = true;
                this.navigation_ready = false;
                this.host_recovery.events = Some(Vec::new());
                this.navigate(Destination::Overview, cx);
                assert!(this.pending_navigation.is_some());
                this.new_session(cx);
                this.host_recovery.events = None;
                this.finish_navigation_bootstrap(cx);

                assert!(
                    !this.navigation_only,
                    "the visible computer must leave catalog mode"
                );
                this.selected_session = Some("remote-task".into());
                this.draft = false;
                this.handle_service_event(
                    AgentServiceEvent::TimelineItem {
                        session_id: "remote-task".into(),
                        run_id: Some("run".into()),
                        item: item("reply", "message", Some("the answer")),
                    },
                    cx,
                );
                assert!(!this.timeline.is_empty(), "the reply must be shown");
            });
        }

        /// Whatever left a catalog on screen, a send never runs from it:
        /// it leaves catalog mode and waits for background runtime setup.
        #[gpui::test]
        fn sending_from_a_catalog_leaves_it_before_anything_runs(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.selected_session = None;
                this.project_root = Some(absolute_fixture_root("remote"));
                this.navigation_only = true;
                this.navigation_ready = true;
                // Navigation is ready, but background runtime setup is pending.
                this.booting = true;
                this.send_text("hello".into(), cx);
                assert!(!this.navigation_only);
                assert!(this.booting);
                assert!(this.pending_first_send.is_none(), "nothing was sent");
            });
        }

        #[gpui::test]
        fn draft_project_intent_survives_a_pending_catalog(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_only = true;
                this.navigation_ready = false;
                this.selected_session = None;
                this.host_recovery.events = Some(Vec::new());
                let destination = Destination::DraftProject(absolute_fixture_root("target"));
                this.navigate(destination.clone(), cx);
                assert_eq!(
                    this.pending_navigation.as_ref().map(|(_, target)| target),
                    Some(&destination)
                );
                this.host_recovery.events = None;
                this.finish_navigation_bootstrap(cx);
                assert!(this.pending_navigation.is_none());
                assert!(this.draft);
                assert!(this.root_selecting);
                assert!(this.selected_session.is_none());
            });
        }

        /// Explicit sidebar task selection still loads the requested task.
        #[gpui::test]
        fn opening_a_catalog_task_still_selects_that_task(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.navigation_only = true;
                this.navigation_ready = true;
                this.selected_session = None;
                this.navigate(Destination::Task("chosen".into()), cx);
                assert!(!this.navigation_only);
                assert!(!this.draft);
                assert_eq!(this.loading_session.as_deref(), Some("chosen"));
            });
        }

        /// Exercise the actual menu actions. Both remote targets and the
        /// new-folder action carry draft intent; ordinary browsing stays ordinary.
        #[gpui::test]
        fn project_menu_carries_draft_intent_between_computers(cx: &mut TestAppContext) {
            use crate::ui::chat::computers::Project;
            let requests = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.selected_session = None;
                this.draft = true;
                let computers = [None, Some("remote-one"), Some("remote-two")]
                    .into_iter()
                    .map(|key| Computer {
                        key: key.map(str::to_owned),
                        label: key.unwrap_or("Local").into(),
                        backend: None,
                        host_epoch: 0,
                        project_names: HashMap::new(),
                        projects: vec![Project {
                            path: absolute_fixture_root("project"),
                            label: "Project".into(),
                        }],
                        sessions: Vec::new(),
                        activity: TaskActivity::default(),
                        pinned: Vec::new(),
                        loading: false,
                        error: None,
                    })
                    .collect();
                this.picker_projects_fixture = Some(
                    [None, Some("remote-one"), Some("remote-two")]
                        .into_iter()
                        .map(|key| {
                            (
                                key.map(str::to_owned),
                                recent_root(&absolute_fixture_root("project")),
                            )
                        })
                        .collect(),
                );
                this.set_computers(Arc::new(computers), cx);
            });
            cx.update(|_, cx| {
                let requests = requests.clone();
                cx.subscribe(&chat, move |_, request: &Navigate, _| {
                    requests.borrow_mut().push(request.clone());
                })
                .detach();
            });
            for (row, computer, destination) in [
                (
                    "computer-1-scratch",
                    "remote-one",
                    Destination::ScratchProject,
                ),
                (
                    "computer-1-project-0",
                    "remote-one",
                    Destination::DraftRecentProject(absolute_fixture_root("project")),
                ),
                (
                    "computer-2-project-0",
                    "remote-two",
                    Destination::DraftRecentProject(absolute_fixture_root("project")),
                ),
                (
                    "computer-2-new-project",
                    "remote-two",
                    Destination::DraftNewProject,
                ),
            ] {
                press(cx, "root-picker");
                // With multiple computers, later rows can be below the
                // viewport. Keyboard navigation reveals the real row before
                // clicking; a clipped debug rectangle is not a click target.
                let target = gpui::ElementId::from(row);
                for _ in 0..16 {
                    cx.simulate_keystrokes("down");
                    if cx.update(|_, app| chat.read(app).popup.highlighted() == Some(&target)) {
                        break;
                    }
                }
                assert_eq!(
                    cx.update(|_, app| chat.read(app).popup.highlighted().cloned()),
                    Some(target)
                );
                cx.run_until_parked();
                let viewport = cx
                    .debug_bounds("computer-project-menu")
                    .expect("menu viewport");
                let item = cx.debug_bounds(row).expect("revealed project row");
                assert!(item.center().y >= viewport.top() && item.center().y <= viewport.bottom());
                press(cx, row);
                assert_eq!(
                    requests.borrow_mut().pop(),
                    Some(Navigate {
                        computer: Some(computer.into()),
                        destination
                    })
                );
            }
            // Without draft intent the same row browses ordinarily. A saved
            // task shows no folder picker, so the pane stays unselected.
            chat.update(cx, |this, cx| {
                this.draft = false;
                cx.notify();
            });
            press(cx, "root-picker");
            press(cx, "computer-1-project-0");
            assert_eq!(
                requests.borrow_mut().pop(),
                Some(Navigate {
                    computer: Some("remote-one".into()),
                    destination: Destination::RecentProject(absolute_fixture_root("project")),
                })
            );
        }
    }

    mod send_feedback_tests {
        use super::*;

        #[gpui::test]
        fn first_send_immediately_leaves_the_hero_without_inventing_history(
            cx: &mut TestAppContext,
        ) {
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.selected_session = None;
                this.project_root = Some(absolute_fixture_root("draft"));
                this.new_session(cx);
            });
            chat.update(cx, |this, cx| {
                let composer = this.composer.clone().unwrap();
                composer.update(cx, |input, cx| input.set_text("first message", cx));
                assert!(this.shows_empty_state());
                this.send_inner(cx);
                assert!(
                    !this.shows_empty_state(),
                    "the click leaves the hero immediately"
                );
                assert!(this.send_pending());
                assert!(this.timeline.is_empty(), "only the host writes history");
                assert!(
                    this.active_runs.is_empty(),
                    "a preview is not an admitted run"
                );
                assert_eq!(this.composer_text(cx).as_deref(), Some("first message"));
                this.fail_new_session("creation failed".into(), cx);
                assert!(this.shows_empty_state());
                assert!(!this.send_pending());
                assert_eq!(this.composer_text(cx).as_deref(), Some("first message"));
            });
        }

        #[gpui::test]
        fn existing_send_feedback_is_immediate_and_blocks_only_duplicate_admission(
            cx: &mut TestAppContext,
        ) {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.selected_session = Some("s1".into());
                this.replace_timeline(vec![user_item("old", "earlier")]);
            });
            chat.update(cx, |this, cx| {
                let composer = this.composer.clone().unwrap();
                composer.update(cx, |input, cx| input.set_text("next message", cx));
                this.send_inner(cx);
                assert!(this.send_pending());
                assert_eq!(this.sending_previews.len(), 1);
                assert!(this.composer_text(cx).unwrap().is_empty());
                assert_eq!(this.timeline.len(), 1);
                composer.update(cx, |input, cx| input.set_text("a newer draft", cx));
                this.send_inner(cx);
                assert_eq!(this.sending_previews.len(), 1, "no duplicate request");
                assert_eq!(this.composer_text(cx).as_deref(), Some("a newer draft"));
                this.selected_session = Some("other".into());
                assert!(!this.send_pending(), "feedback is scoped to its task");
            });
        }

        fn pending(this: &mut ChatScreen, id: &str) {
            this.sending_previews.insert(
                id.into(),
                sending::SendPreview::new(Some("s1".into()), "new message", &[])
                    .capture_timeline(&this.timeline),
            );
        }

        #[gpui::test]
        fn resolved_skill_waiting_for_admission_preserves_the_command_and_newer_draft(
            cx: &mut TestAppContext,
        ) {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.selected_session = Some("s1".into());
                this.replace_timeline(vec![user_item("old", "earlier")]);
                pending(this, "first-send");
            });
            chat.update(cx, |this, cx| {
                let composer = this.composer.clone().unwrap();
                // Resolving a skill is asynchronous, and its invocation has
                // already been cleared by the time its prompt arrives here.
                for (selected, draft, expected) in [
                    ("s1", "", "/review changes"),
                    ("s1", "a newer draft", "a newer draft"),
                    ("other", "", ""),
                ] {
                    this.selected_session = Some(selected.into());
                    composer.update(cx, |input, cx| input.set_text(draft, cx));
                    this.send_resolved_skill(
                        "s1",
                        "/review changes",
                        "expanded review instructions".into(),
                        this.sent_mode("s1"),
                        cx,
                    );
                    assert_eq!(this.composer_text(cx).as_deref(), Some(expected));
                    assert_eq!(
                        this.prompt_history.last().map(String::as_str),
                        Some("/review changes")
                    );
                    assert_eq!(
                        this.sending_previews.len(),
                        1,
                        "no second admission or retry"
                    );
                    assert!(this.sending_previews.contains_key("first-send"));
                    assert_eq!(this.timeline.len(), 1, "no invented history");
                    assert!(
                        this.notice
                            .as_ref()
                            .unwrap()
                            .resolve()
                            .starts_with("Skill not sent")
                    );
                }
            });
        }

        #[gpui::test]
        fn acknowledgement_waits_for_its_run_projection(cx: &mut TestAppContext) {
            use maple_agent::agent::AgentRunEvent;
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.replace_timeline(vec![user_item("old", "previous")]);
                pending(this, "send");
                this.acknowledge_send_preview("send", "our-run");
                assert!(
                    !this.send_pending(),
                    "admission no longer blocks next draft"
                );
                assert!(this.sending_previews["send"].body_visible());
                this.handle_run_event(
                    "s1",
                    "other-run",
                    AgentRunEvent::TimelineItem(user_item("other", "another controller")),
                    cx,
                );
                assert!(
                    this.sending_previews["send"].body_visible(),
                    "unrelated run cannot retire our body"
                );
                this.handle_run_event(
                    "s1",
                    "our-run",
                    AgentRunEvent::TimelineItem(user_item("old", "previous")),
                    cx,
                );
                assert!(
                    this.sending_previews["send"].body_visible(),
                    "replayed old row is not our projection"
                );
                this.handle_run_event(
                    "s1",
                    "our-run",
                    AgentRunEvent::TimelineItem(user_item("sent", "new message")),
                    cx,
                );
                assert!(this.sending_previews.is_empty());
                assert_eq!(
                    this.timeline
                        .iter()
                        .filter(|item| item.id == "sent")
                        .count(),
                    1
                );
            });
        }

        #[gpui::test]
        fn projection_before_acknowledgement_yields_to_the_canonical_body(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                pending(this, "send");
                this.handle_service_event(
                    AgentServiceEvent::TimelineItem {
                        session_id: "s1".into(),
                        run_id: Some("run".into()),
                        item: user_item("sent", "new message"),
                    },
                    cx,
                );
                assert!(
                    this.send_pending(),
                    "event does not pretend to acknowledge admission"
                );
                assert!(
                    !this.sending_previews["send"].body_visible(),
                    "one visible user bubble"
                );
                this.acknowledge_send_preview("send", "run");
                assert!(this.sending_previews.is_empty());
                assert_eq!(this.timeline.len(), 1);
            });
        }

        #[gpui::test]
        fn snapshots_and_terminal_events_retire_presentation_without_replaying(
            cx: &mut TestAppContext,
        ) {
            use maple_agent::agent::{AgentRunEvent, AgentRunTerminal};
            let chat = screen(cx);
            chat.update(cx, |this, cx| {
                this.replace_timeline(vec![user_item("old", "previous")]);
                pending(this, "send");
                this.acknowledge_send_preview("send", "run");
                this.replace_timeline(vec![user_item("old", "previous")]);
                assert!(this.sending_previews["send"].body_visible());
                this.replace_timeline(vec![
                    user_item("old", "previous"),
                    user_item("new", "new message"),
                ]);
                assert!(this.sending_previews.is_empty());

                pending(this, "failed-run");
                this.acknowledge_send_preview("failed-run", "terminal");
                this.handle_run_event(
                    "s1",
                    "terminal",
                    AgentRunEvent::Finished(AgentRunTerminal::Completed),
                    cx,
                );
                assert!(
                    this.sending_previews.is_empty(),
                    "terminal without user row cannot strand feedback"
                );
                pending(this, "fast-run");
                this.handle_run_event(
                    "s1",
                    "fast",
                    AgentRunEvent::Finished(AgentRunTerminal::Completed),
                    cx,
                );
                this.acknowledge_send_preview("fast-run", "fast");
                assert!(
                    this.sending_previews.is_empty(),
                    "terminal may beat admission reply"
                );
            });
        }

        #[gpui::test]
        fn queued_or_steering_admission_needs_no_new_user_row(cx: &mut TestAppContext) {
            let chat = screen(cx);
            chat.update(cx, |this, _| {
                this.sending_previews.insert(
                    "queued".into(),
                    sending::SendPreview::new(Some("s1".into()), "queue me", &[]).status_only(),
                );
                assert!(this.send_pending());
                assert!(!this.sending_previews["queued"].body_visible());
                this.acknowledge_send_preview("queued", "existing-run");
                assert!(!this.send_pending());
                assert!(!this.has_send_feedback());
            });
        }

        #[gpui::test]
        fn late_failure_keeps_the_new_draft_and_belongs_to_its_original_task(
            cx: &mut TestAppContext,
        ) {
            let (chat, cx) = chat_window(cx, |_, _| {});
            chat.update(cx, |this, cx| {
                pending(this, "send");
                this.selected_session = Some("other".into());
                this.replace_timeline(vec![user_item("other-message", "another task")]);
                this.awaiting_first_token = true;
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.set_text("newer draft", cx));
                this.draft_attachments = vec![DraftAttachment::for_test(2, "new.png", false)];
                this.finish_send(
                    "send".into(),
                    UnresolvedSend {
                        backend: this.backend.clone(),
                        outcome: None,
                        session: "s1".into(),
                        text: "original".into(),
                        attachments: vec![DraftAttachment::for_test(1, "original.png", false)],
                        from_composer: true,
                    },
                    Err("failed".into()),
                    cx,
                );
                assert!(this.sending_previews.is_empty());
                assert_eq!(this.timeline.len(), 1, "no failure row in another task");
                assert!(
                    this.awaiting_first_token,
                    "another task's waiting state stays intact"
                );
                assert_eq!(this.composer_text(cx).as_deref(), Some("newer draft"));
                assert_eq!(this.draft_attachments[0].name, "new.png");
                assert_eq!(this.unresolved_sends["send"].text, "original");
                assert_eq!(
                    this.unresolved_sends["send"].attachments[0].name,
                    "original.png"
                );
                // Returning to an empty original task recovers the retained draft.
                this.selected_session = Some("s1".into());
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.clear(cx));
                this.draft_attachments.clear();
                this.apply_send_receipt(
                    "send",
                    Some(crate::host::receipts::Outcome::Finished(Err(
                        "failed".into()
                    ))),
                    cx,
                );
                assert_eq!(this.composer_text(cx).as_deref(), Some("original"));
                assert_eq!(this.draft_attachments[0].name, "original.png");
            });
        }

        #[gpui::test]
        fn send_button_preserves_first_draft_when_task_creation_fails(cx: &mut TestAppContext) {
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.selected_session = None;
                this.project_root = Some(absolute_fixture_root("draft"));
                this.new_session(cx);
            });
            chat.update(cx, |this, cx| {
                this.composer
                    .clone()
                    .unwrap()
                    .update(cx, |input, cx| input.set_text("first message", cx));
                cx.notify();
            });
            press(cx, "send-message");
            // The isolated backend deliberately has no running agent. Wait
            // for that exact outcome rather than racing its fast callback.
            wait_until(&chat, cx, "first create rejection", |this| {
                this.notice.as_ref().map(UiText::resolve).as_deref()
                    == Some("Agent runtime is not running")
            });
            chat.update(cx, |this, cx| {
                assert!(this.pending_first_send.is_none());
                assert!(!this.send_pending());
                assert!(this.shows_empty_state());
                assert_eq!(
                    this.composer_text(cx).as_deref(),
                    Some("first message"),
                    "button must not double-clear or lose the deferred first message"
                );
                assert!(
                    this.prompt_history
                        .iter()
                        .any(|prompt| prompt == "first message")
                );
            });
        }

        #[gpui::test]
        fn navigation_loading_keeps_the_header_and_composer_in_place(cx: &mut TestAppContext) {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.loading_session = None;
                this.root_selecting = false;
                this.booting = false;
            });
            let slot = cx
                .debug_bounds("navigation-loading-slot")
                .expect("reserved inline slot");
            let header = cx.debug_bounds("chat-header").unwrap();
            let composer = cx.debug_bounds("send-message").unwrap();
            chat.update(cx, |this, cx| {
                this.loading_session = Some("opening".into());
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("navigation-loading-slot"), Some(slot));
            assert_eq!(cx.debug_bounds("chat-header"), Some(header));
            assert_eq!(cx.debug_bounds("send-message"), Some(composer));
            chat.update(cx, |this, cx| {
                this.finish_loading("opening");
                cx.notify();
            });
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("navigation-loading-slot"), Some(slot));
            assert_eq!(cx.debug_bounds("send-message"), Some(composer));
        }

        /// The level rides on the model chip once it is known; the chip
        /// keeps its place and height while levels load or the model
        /// changes.
        #[gpui::test]
        fn model_chip_names_the_thinking_level_without_moving(cx: &mut TestAppContext) {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.selected_model = Some("model-a".into());
                this.thinking = None;
                this.thinking_loading = true;
            });
            let initial = cx.debug_bounds("model-picker").expect("chip while loading");
            chat.update(cx, |this, cx| {
                this.thinking_loading = false;
                this.thinking = Some(AgentThinkingState {
                    levels: vec![ThinkingLevel::Low, ThinkingLevel::High],
                    current: ThinkingLevel::High,
                    recommended: None,
                });
                cx.notify();
            });
            cx.run_until_parked();
            let named = cx.debug_bounds("model-picker").expect("chip with a level");
            assert_eq!(named.origin, initial.origin);
            assert_eq!(named.size.height, initial.size.height);
            assert!(
                named.size.width > initial.size.width,
                "the chip names the level"
            );
            chat.update(cx, |this, cx| {
                this.selected_model = Some("different-model".into());
                this.thinking = None;
                this.thinking_loading = true;
                cx.notify();
            });
            cx.run_until_parked();
            let changed = cx
                .debug_bounds("model-picker")
                .expect("chip after model change");
            assert_eq!(changed.size.height, initial.size.height);
            assert_eq!(changed.origin.y, initial.origin.y);
        }

        /// In a narrow window the chips wrap onto a second line. Neither the
        /// model chip nor the row squeezes below its contents, which drew
        /// the effort word over Integrations and the last chips under Send.
        #[gpui::test]
        fn narrow_windows_wrap_the_chips_instead_of_overlapping_them(cx: &mut TestAppContext) {
            let (_chat, cx) = chat_window(cx, |this, _| {
                this.models = vec!["model-a".to_string()];
                this.model_labels
                    .insert("model-a".to_string(), "DeepSeek V4.1 Flash".to_string());
                this.selected_model = Some("model-a".into());
                this.thinking = Some(AgentThinkingState {
                    levels: vec![ThinkingLevel::Low, ThinkingLevel::High, ThinkingLevel::Max],
                    current: ThinkingLevel::Max,
                    recommended: None,
                });
            });
            let chips = [
                "model-picker",
                "mcp-menu",
                "permission-mode-menu",
                "web-toggle",
            ];
            let wide = cx.debug_bounds("model-picker").expect("model chip");
            cx.simulate_resize(gpui::size(px(760.), px(800.)));
            cx.run_until_parked();
            let narrow = cx.debug_bounds("model-picker").expect("model chip");
            assert_eq!(
                narrow.size, wide.size,
                "the model chip keeps its name and effort"
            );
            let send = cx.debug_bounds("send-message").expect("Send");
            let bounds: Vec<_> = chips
                .iter()
                .filter_map(|id| cx.debug_bounds(id).map(|bounds| (*id, bounds)))
                .collect();
            assert!(bounds.len() >= 3, "the chips render: {bounds:?}");
            for (i, (id, chip)) in bounds.iter().enumerate() {
                assert!(chip.right() <= send.left(), "{id} reaches under Send");
                for (other_id, other) in &bounds[i + 1..] {
                    assert!(!chip.intersects(other), "{id} overlaps {other_id}");
                }
            }
        }

        /// A chat whose model offers `levels`, at `current`, with a save in
        /// flight: picks then wait in the queue, where tests can read them
        /// without the backend answering.
        fn effort_window(
            cx: &mut TestAppContext,
            levels: Vec<ThinkingLevel>,
            current: ThinkingLevel,
        ) -> (Entity<ChatScreen>, &mut gpui::VisualTestContext) {
            chat_window(cx, move |this, _| {
                this.models = vec!["model-a".to_string(), "model-b".to_string()];
                this.selected_model = Some("model-a".to_string());
                this.thinking = Some(AgentThinkingState {
                    levels,
                    current,
                    recommended: None,
                });
                this.thinking_saving = true;
            })
        }

        fn queued(
            chat: &Entity<ChatScreen>,
            cx: &mut gpui::VisualTestContext,
        ) -> Option<ThinkingLevel> {
            chat.update(cx, |this, _| this.queued_thinking())
        }

        /// Left and Right step through the selected model's own levels,
        /// stopping at either end, while Up, Down and Enter pick a model.
        #[gpui::test]
        fn arrow_keys_step_the_effort_and_pick_a_model(cx: &mut TestAppContext) {
            use ThinkingLevel::{High, Low, Max};
            let (chat, cx) = effort_window(cx, vec![Low, High, Max], High);
            press(cx, "model-picker");
            assert_eq!(open_menu(&chat, cx), "Model");
            cx.simulate_keystrokes("right");
            assert_eq!(queued(&chat, cx), Some(Max));
            cx.simulate_keystrokes("right");
            assert_eq!(queued(&chat, cx), Some(Max), "Max is the last stop");
            cx.simulate_keystrokes("left left");
            assert_eq!(queued(&chat, cx), Some(Low), "Medium is not a stop");
            cx.simulate_keystrokes("left");
            assert_eq!(queued(&chat, cx), Some(Low));
            assert_eq!(open_menu(&chat, cx), "Model", "steps keep it open");
            cx.simulate_keystrokes("down down enter");
            assert_eq!(open_menu(&chat, cx), "", "a pick closes it");
            assert_eq!(
                chat.update(cx, |this, _| this.selected_model.clone())
                    .as_deref(),
                Some("model-b")
            );
        }

        /// The same place on the track is a different level on models with
        /// different levels; a drag previews the level under the thumb and
        /// a release picks it.
        #[gpui::test]
        fn the_slider_spreads_each_models_levels_across_the_track(cx: &mut TestAppContext) {
            use ThinkingLevel::{High, Low, Max, Off, Xhigh};
            let (chat, cx) = effort_window(cx, vec![Low, High, Max], High);
            for (levels, at_a_third) in [
                (vec![Low, High, Max], High),
                (vec![Off, Low, High, Xhigh, Max], Low),
            ] {
                chat.update(cx, |this, cx| {
                    this.popup.close(cx);
                    this.thinking_queued = None;
                    this.thinking = Some(AgentThinkingState {
                        levels: levels.clone(),
                        current: High,
                        recommended: None,
                    });
                });
                press(cx, "model-picker");
                let track = cx.debug_bounds("effort-slider").expect("slider");
                // The thumb's centre travels between the rounded ends.
                let end = crate::ui::effort_slider::TRACK_HEIGHT / 2.;
                let at = |fraction: f32| {
                    gpui::point(
                        track.left() + end + (track.size.width - end * 2.) * fraction,
                        track.center().y,
                    )
                };
                cx.simulate_mouse_down(at(0.3), gpui::MouseButton::Left, Default::default());
                let preview = chat.update(cx, |this, _| this.effort_preview);
                assert_eq!(preview, Some(at_a_third), "{levels:?}");
                cx.simulate_mouse_move(at(1.2), gpui::MouseButton::Left, Default::default());
                let preview = chat.update(cx, |this, _| this.effort_preview);
                assert_eq!(preview, Some(Max), "past the end is the last stop");
                cx.simulate_mouse_up(at(1.2), gpui::MouseButton::Left, Default::default());
                cx.run_until_parked();
                assert_eq!(chat.update(cx, |this, _| this.effort_preview), None);
                assert_eq!(queued(&chat, cx), Some(Max), "{levels:?}");
            }
        }

        /// Reset goes back to the level the host recommends for the model,
        /// its catalog default (Max, as on Kimi K3.1 Pro), and rests while
        /// that is the level. A host that names none offers no reset.
        #[gpui::test]
        fn reset_returns_to_the_recommended_level(cx: &mut TestAppContext) {
            use ThinkingLevel::{High, Low, Max};
            let (chat, cx) = effort_window(cx, vec![Low, High, Max], Max);
            press(cx, "model-picker");
            press(cx, "effort-reset");
            assert_eq!(queued(&chat, cx), None, "no recommendation");
            chat.update(cx, |this, cx| {
                if let Some(state) = &mut this.thinking {
                    state.recommended = Some(Max);
                }
                cx.notify();
            });
            press(cx, "effort-reset");
            assert_eq!(queued(&chat, cx), None, "already recommended");
            cx.simulate_keystrokes("left");
            assert_eq!(queued(&chat, cx), Some(High));
            press(cx, "effort-reset");
            assert_eq!(queued(&chat, cx), Some(Max), "the default, not Medium");
        }

        /// The catalog decides the sections: its groups in its order, each
        /// model under the group it names, in the list's order. A group this
        /// build has no translation for shows the served label, a model
        /// without a served group lists last under "More models", and a
        /// catalog that serves no groups names none.
        #[test]
        fn models_list_in_the_catalogs_groups() {
            use crate::ui::chat::composer::ModelSections;
            let catalog: maple_sdk::ModelCatalogResponse =
                serde_json::from_value(serde_json::json!({
                    "object": "list",
                    "groups": [
                        {"id": "capable", "label": "Most capable"},
                        {"id": "uncensored", "label": "Uncensored"},
                        {"id": "private", "label": "Private preview"},
                        {"id": "fast", "label": "Fast & cheap"},
                        {"id": "empty", "label": "No models"},
                    ],
                    "data": [
                        {"id": "flash", "group": "fast", "badges": ["New"]},
                        {"id": "gemma", "group": "fast"},
                        {"id": "ungrouped"},
                        {"id": "kimi", "group": "capable"},
                        {"id": "preview", "group": "private"},
                        {"id": "unlisted-group", "group": "retired"},
                        {"id": "glm", "group": "capable"},
                        {"id": "uncensored", "group": "uncensored", "badges": ["Beta", "Popular"]},
                    ],
                }))
                .expect("catalog");
            let sections = ModelSections::from_catalog(&catalog);
            let models: Vec<String> = catalog.data.iter().map(|model| model.id.clone()).collect();
            let listed: Vec<(Option<String>, Vec<&str>)> = sections
                .group(&models)
                .into_iter()
                .map(|(heading, models)| (heading.map(|heading| heading.to_string()), models))
                .collect();
            assert_eq!(
                listed,
                vec![
                    (Some("Most capable".to_string()), vec!["kimi", "glm"]),
                    (Some("Uncensored".to_string()), vec!["uncensored"]),
                    (Some("Private preview".to_string()), vec!["preview"]),
                    (Some("Fast & cheap".to_string()), vec!["flash", "gemma"]),
                    (
                        Some("More models".to_string()),
                        vec!["ungrouped", "unlisted-group"]
                    ),
                ]
            );
            assert!(sections.is_new("flash"));
            assert!(!sections.is_new("uncensored"));
            assert!(!sections.is_new("glm"));
            assert!(sections.is_popular("uncensored"));
            assert!(!sections.is_popular("glm"));

            let ungrouped = vec!["model-a".to_string(), "model-b".to_string()];
            assert_eq!(
                ModelSections::default().group(&ungrouped),
                vec![(None, vec!["model-a", "model-b"])]
            );
        }

        /// The chip opens the models with the selected one's slider under
        /// them, no taller than a model row so the list keeps the eye; a
        /// pick closes the panel, and `/model` opens the same one.
        #[gpui::test]
        fn the_panel_puts_the_models_above_the_slider(cx: &mut TestAppContext) {
            let (chat, cx) = effort_window(
                cx,
                vec![ThinkingLevel::Low, ThinkingLevel::High],
                ThinkingLevel::High,
            );
            press(cx, "model-picker");
            let row = cx.debug_bounds("model-model-b").expect("model row");
            let slider = cx.debug_bounds("effort-slider").expect("slider");
            assert!(row.bottom() <= slider.top(), "models first, effort below");
            assert!(
                slider.size.height <= row.size.height,
                "the slider ({slider:?}) stays within a row's height ({row:?})"
            );
            press(cx, "model-model-b");
            assert_eq!(open_menu(&chat, cx), "");
            assert_eq!(
                chat.update(cx, |this, _| this.selected_model.clone())
                    .as_deref(),
                Some("model-b")
            );
            // The runtime's answer for the new model's levels, then `/model`.
            chat.update(cx, |this, cx| {
                this.thinking = Some(AgentThinkingState {
                    levels: vec![ThinkingLevel::Low, ThinkingLevel::High],
                    current: ThinkingLevel::High,
                    recommended: None,
                });
                assert!(this.try_command(None, "/model", cx));
            });
            cx.run_until_parked();
            assert_eq!(open_menu(&chat, cx), "Model");
            assert!(cx.debug_bounds("effort-slider").is_some());
        }

        /// A model that does not think says so where the slider would be.
        #[gpui::test]
        fn a_model_without_thinking_shows_no_slider(cx: &mut TestAppContext) {
            let (_chat, cx) = effort_window(cx, vec![ThinkingLevel::Off], ThinkingLevel::Off);
            press(cx, "model-picker");
            assert!(cx.debug_bounds("effort-status").is_some());
            assert!(cx.debug_bounds("effort-slider").is_none());
        }

        /// Levels that failed to load offer Retry as a row the keyboard
        /// reaches, and it keeps the panel open while they load again.
        #[gpui::test]
        fn retry_for_failed_levels_is_a_row_the_keyboard_reaches(cx: &mut TestAppContext) {
            let (chat, cx) = chat_window(cx, |this, _| {
                this.models = vec!["model-a".to_string()];
                this.selected_model = Some("model-a".into());
            });
            // The levels' read failed.
            chat.update(cx, |this, cx| {
                this.thinking = None;
                this.thinking_loading = false;
                this.thinking_saving = false;
                cx.notify();
            });
            cx.run_until_parked();
            press(cx, "model-picker");
            assert!(cx.debug_bounds("effort-status").is_some());
            assert!(cx.debug_bounds("retry-thinking").is_some());
            let highlighted = |cx: &mut gpui::VisualTestContext| {
                cx.update(|_window, app| chat.read(app).popup.highlighted().cloned())
            };
            let retry = Some(gpui::ElementId::from("retry-thinking"));
            for _ in 0..2 {
                if highlighted(cx) != retry {
                    cx.simulate_keystrokes("down");
                }
            }
            assert_eq!(highlighted(cx), retry, "Down reaches Retry");
            let before = chat.update(cx, |this, _| this.thinking_generation);
            cx.simulate_keystrokes("enter");
            assert_eq!(open_menu(&chat, cx), "Model", "Retry keeps the panel open");
            assert!(
                chat.update(cx, |this, _| this.thinking_generation) > before,
                "the levels load again"
            );
        }

        #[gpui::test]
        fn pending_first_send_renders_at_the_conversation_position(cx: &mut TestAppContext) {
            // Asserts the preview's settled place, not its entrance.
            cx.update(|cx| cx.set_reduce_motion(true));
            let (chat, cx) = chat_window(cx, |this, cx| {
                this.selected_session = None;
                this.draft = true;
                this.session_setup_pending = true;
                this.pending_first_send = Some(FirstSend::Message {
                    text: "hello".into(),
                    steer: false,
                });
                this.first_send_preview =
                    Some(sending::SendPreview::new(None, "hello", &[]).status_only());
                let composer = cx.new(|cx| TextInput::new("Message", cx));
                composer.update(cx, |input, cx| input.set_text("hello", cx));
                this.composer = Some(composer);
            });
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("pending-send-body").is_none(),
                "the visible editable draft is not duplicated"
            );
            let input_focus = chat.update(cx, |this, cx| {
                this.composer.as_ref().unwrap().read(cx).focus_handle(cx)
            });
            cx.update(|window, app| window.focus(&input_focus, app));
            cx.simulate_keystrokes("end x");
            assert_eq!(
                chat.update(cx, |this, cx| this.composer_text(cx)),
                Some("hellox".into()),
                "focused composer remains mounted while creating"
            );
            let preview = cx.debug_bounds("pending-send").expect("immediate preview");
            let composer = cx.debug_bounds("composer-box").expect("composer");
            assert!(preview.bottom() <= composer.top());
            assert!(
                composer.top() > px(500.),
                "composer stays at bottom, not hero center"
            );
        }
    }
}
