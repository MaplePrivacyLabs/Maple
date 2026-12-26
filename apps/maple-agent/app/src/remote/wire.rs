pub use maple_work_remote::wire::*;

// Check the shared wire fixtures against the desktop runtime's full types.
#[cfg(test)]
mod tests {
    use super::*;
    /// A task's level rides its summary as an optional field, so it needs
    /// no version or capability: a released host's summary without it
    /// decodes, a released controller ignores a field it does not know,
    /// and a level this build does not know reads as none instead of
    /// failing the frame.
    #[test]
    fn a_summarys_thinking_level_is_optional_in_both_directions() {
        use maple_agent::agent::{AgentSessionSummary, ThinkingLevel};
        let examples: serde_json::Value =
            serde_json::from_str(include_str!("wire_v7.json")).unwrap();
        let released = examples["events"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|event| event["Event"]["SessionUpdated"].get("session"))
            .expect("a released summary")
            .clone();
        let summary: AgentSessionSummary = serde_json::from_value(released.clone()).unwrap();
        assert_eq!(summary.thinking_level, None);
        assert_eq!(serde_json::to_value(&summary).unwrap(), released);

        let mut leveled = released.clone();
        leveled["thinkingLevel"] = "high".into();
        let summary: AgentSessionSummary = serde_json::from_value(leveled.clone()).unwrap();
        assert_eq!(summary.thinking_level, Some(ThinkingLevel::High));
        assert_eq!(serde_json::to_value(&summary).unwrap(), leveled);

        let mut newer = released.clone();
        newer["thinkingLevel"] = "a-later-level".into();
        newer["aLaterField"] = true.into();
        let summary: AgentSessionSummary = serde_json::from_value(newer).unwrap();
        assert_eq!(summary.thinking_level, None);

        let released = examples["tasks"]["Response"]["result"]["Ok"]["tasks"][0].clone();
        let task: maple_agent::store::TaskSummary =
            serde_json::from_value(released.clone()).unwrap();
        assert_eq!(task.thinking_level, None);
        let mut leveled = released;
        leveled["thinking_level"] = "high".into();
        let task: maple_agent::store::TaskSummary =
            serde_json::from_value(leveled.clone()).unwrap();
        assert_eq!(serde_json::to_value(&task).unwrap(), leveled);
        assert_eq!(
            crate::backend::paging::summary_to_session(task).thinking_level,
            Some(ThinkingLevel::High)
        );
    }

    #[test]
    fn wire_seven_examples_are_stable() {
        let examples: serde_json::Value =
            serde_json::from_str(include_str!("wire_v7.json")).unwrap();
        fn check<T: serde::de::DeserializeOwned + serde::Serialize>(value: &serde_json::Value) {
            let decoded: T = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(decoded).unwrap(), *value);
        }
        check::<Hello>(&examples["hello"]);
        check::<Hello>(&examples["pair"]);
        check::<super::super::streams::Header>(&examples["header"]);
        check::<Command>(&examples["command"]);
        check::<Result<(), Refusal>>(&examples["refusal"]);
        for key in ["image", "failure", "tasks", "receipt", "resync", "project"] {
            check::<crate::host::protocol::Message>(&examples[key]);
        }
        check::<Command>(&examples["send"]);
        check::<super::super::streams::Header>(&examples["upload_header"]);
        check::<super::super::uploads::Upload>(&examples["upload"]);
        for key in [
            "upload_admission_ready",
            "upload_admission_complete",
            "upload_admission_error",
        ] {
            check::<Result<super::super::uploads::Admission, String>>(&examples[key]);
        }
        check::<crate::host::protocol::Message>(&examples["upload_ack"]);
        check::<maple_agent::store::StoredAttachment>(
            &examples["upload_ack"]["Response"]["result"]["Ok"],
        );
        for key in ["upload_status", "cancel_upload"] {
            check::<Command>(&examples[key]);
            check::<(String, crate::backend::AttachmentUploadRequest)>(&examples[key]["params"]);
        }
        for value in examples["upload_status_replies"].as_array().unwrap() {
            check::<crate::host::protocol::Message>(value);
            check::<maple_agent::store::AttachmentUploadStatus>(&value["Response"]["result"]["Ok"]);
        }
        check::<crate::host::protocol::Message>(&examples["cancel_upload_reply"]);
        check::<()>(&examples["cancel_upload_reply"]["Response"]["result"]["Ok"]);
        assert!(
            Method::parse("import_attachment").is_err(),
            "local source paths never reach a remote filesystem importer"
        );
        check::<Command>(&examples["rename_project"]);
        check::<maple_agent::agent::RecentProjectRoot>(
            &examples["project"]["Response"]["result"]["Ok"],
        );
        check::<crate::backend::paging::NavigationBootstrap>(&examples["bootstrap"]);
        check::<crate::backend::SelectedProject>(&examples["selected_project"]);
        check::<maple_agent::store::NavigationProjectPage>(&examples["project_page"]);
        check::<(String, maple_agent::agent::AgentSendMessageRequest)>(&examples["send"]["params"]);
        check::<maple_agent::store::NavigationTaskPage>(
            &examples["tasks"]["Response"]["result"]["Ok"],
        );
        check::<maple_agent::store::AttachmentRangeReply>(
            &examples["image"]["Response"]["result"]["Ok"],
        );
        for value in examples["paged_commands"].as_array().unwrap() {
            check::<Command>(value);
        }
        check::<crate::host::receipts::Outcome>(&examples["receipt"]["Response"]["result"]["Ok"]);
        for value in examples["events"].as_array().unwrap() {
            check::<crate::host::protocol::Message>(value);
            let crate::host::protocol::Message::Event(event) =
                serde_json::from_value(value.clone()).unwrap()
            else {
                panic!("expected event");
            };
            assert!(
                super::super::control::remote_event(&event),
                "fixture must exercise a forwarded event"
            );
        }
        assert_eq!(examples["hello"]["version"], VERSION);
    }

    #[test]
    fn optional_folder_command_examples_match_typed_requests() {
        let examples: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("wire_v6_folders.json")).unwrap();
        for value in examples {
            let command: Command = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(&command).unwrap(), value);
            match command.method {
                Method::BrowseProjectFolders => {
                    let _: (String, crate::backend::ProjectFolderRequest) =
                        serde_json::from_value(command.params).unwrap();
                }
                Method::CreateProjectFolder => {
                    let _: (String, String, String) =
                        serde_json::from_value(command.params).unwrap();
                }
                _ => panic!("expected an optional folder command"),
            }
        }
    }
}
