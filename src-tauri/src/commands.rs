use crate::{
    error::{AppError, Result},
    state::*,
};
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use tauri::{State, ipc::Response};

type App<'a> = State<'a, Arc<AppState>>;

pub struct IpcArgs<T>(Option<T>);

impl<T> IpcArgs<T> {
    fn decode(self) -> Result<T> {
        self.0
            .ok_or_else(|| AppError::invalid("Invalid inpaint command arguments"))
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for IpcArgs<T> {
    fn deserialize<D: Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        let input = Value::deserialize(de)?;
        Ok(Self(serde_json::from_value(input).ok()))
    }
}

macro_rules! json_command {
    ($name:ident, $args:ty) => {
        #[tauri::command]
        pub async fn $name(state: App<'_>, args: IpcArgs<$args>) -> Result<Value> {
            let previous = state.token_for_redaction();
            state.redact_reply(state.$name(args.decode()?).await, &previous)
        }
    };
    ($name:ident) => {
        #[tauri::command]
        pub async fn $name(state: App<'_>) -> Result<Value> {
            let previous = state.token_for_redaction();
            state.redact_reply(state.$name().await, &previous)
        }
    };
}

json_command!(get_folders, FolderQuery);
json_command!(list_items, ListItems);
json_command!(get_item_metadata, ItemKey);
json_command!(get_nai_status);
json_command!(estimate_inpaint, EstimateArgs);
json_command!(apply_candidate, ApplyArgs);
json_command!(discard_candidates, DiscardCandidates);
json_command!(undo_item, UndoArgs);

#[tauri::command]
pub async fn generate_inpaint(state: App<'_>, args: IpcArgs<GenerateArgs>) -> Result<Value> {
    let state = state.inner().clone();
    let previous = state.token_for_redaction();
    // Keep balance reconciliation running even if the invoking webview is destroyed.
    let task = state.clone();
    let args = args.decode()?;
    let result = tokio::spawn(async move { task.generate_inpaint(args).await })
        .await
        .map_err(|_| AppError::internal())?;
    state.redact_reply(result, &previous)
}

#[tauri::command]
pub async fn get_item_image(state: App<'_>, args: IpcArgs<ItemImage>) -> Result<Response> {
    let previous = state.token_for_redaction();
    let result = state.get_item_image(args.decode()?).await;
    binary_reply(&state, result, &previous)
}

#[tauri::command]
pub async fn get_candidate_image(state: App<'_>, args: IpcArgs<CandidateId>) -> Result<Response> {
    let task = state.inner().clone();
    let args = args.decode()?;
    binary_reply(
        &state,
        blocking(move || task.get_candidate_image(args)).await,
        "",
    )
}

fn binary_reply(state: &AppState, result: Result<Vec<u8>>, previous: &str) -> Result<Response> {
    result.map(Response::new).map_err(|mut error| {
        let token = state.token_for_redaction();
        error.message =
            crate::error::redact(&crate::error::redact(&error.message, previous), &token);
        error
    })
}

#[tauri::command]
pub async fn get_app_config(state: App<'_>) -> Result<Value> {
    let task = state.inner().clone();
    let previous = state.token_for_redaction();
    state.redact_reply(blocking(move || task.get_app_config()).await, &previous)
}

#[tauri::command]
pub async fn update_nai_settings(state: App<'_>, args: IpcArgs<UpdateSettings>) -> Result<Value> {
    let task = state.inner().clone();
    let args = args.decode()?;
    state.redact_reply(blocking(move || task.update_nai_settings(args)).await, "")
}

#[tauri::command]
pub async fn choose_backup_dir(
    app: tauri::AppHandle,
    args: IpcArgs<FolderDialog>,
) -> Result<Option<PathBuf>> {
    use tauri_plugin_dialog::DialogExt;

    let args = args.decode()?;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title(args.title)
        .pick_folder(move |path| {
            let _ = sender.send(path);
        });
    receiver
        .await
        .map_err(|_| AppError::internal())?
        .map(|path| path.into_path().map_err(|_| AppError::internal()))
        .transpose()
}

#[derive(Deserialize)]
pub struct FolderDialog {
    title: String,
}

#[derive(Deserialize)]
pub struct BackupDir {
    backup_dir: PathBuf,
}

#[tauri::command]
pub async fn set_backup_dir(state: App<'_>, args: IpcArgs<BackupDir>) -> Result<Value> {
    let previous = state.token_for_redaction();
    state.redact_reply(
        state.set_backup_dir(args.decode()?.backup_dir).await,
        &previous,
    )
}

#[derive(Deserialize)]
pub struct Token {
    token: String,
}

#[tauri::command]
pub async fn set_nai_token(state: App<'_>, args: IpcArgs<Token>) -> Result<Value> {
    let previous = state.token_for_redaction();
    let result = state.set_nai_token(Some(&args.decode()?.token)).await;
    state.redact_reply(result, &previous)
}

#[tauri::command]
pub async fn clear_nai_token(state: App<'_>) -> Result<Value> {
    let previous = state.token_for_redaction();
    state.redact_reply(state.set_nai_token(None).await, &previous)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_ipc_arguments_produce_structured_errors_without_echoing_values() {
        let args: IpcArgs<UpdateSettings> =
            serde_json::from_str(r#"{"inpaint_dry_run":"private-token-value"}"#).unwrap();
        let error = serde_json::to_value(args.decode().err().unwrap()).unwrap();
        assert_eq!(error["status"], 400);
        assert!(!error.to_string().contains("private-token-value"));
        let args: IpcArgs<UpdateSettings> =
            serde_json::from_str(r#"{"unsupported":9999}"#).unwrap();
        assert_eq!(args.decode().err().unwrap().status, 400);
    }
}
