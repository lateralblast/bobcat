// Stand-ins for what iOS cannot run: the Java console needs a JVM and a second process. The page
// hides that protocol on iOS; the stubs only keep the command list identical.

use tauri::AppHandle;

const NO: &str = "this console is not available on iOS";

pub mod java_console {
    use super::*;

    pub fn stop() {}

    #[tauri::command]
    pub fn download_java_runtime(app: AppHandle) {
        crate::status(&app, format!("error: {NO}"));
    }

    #[tauri::command]
    pub fn connect_java(app: AppHandle, _ip: String, _user: String, _pass: String, _remember: bool) {
        crate::status(&app, format!("error: {NO}"));
    }

    #[tauri::command]
    pub fn java_zoom(_factor: String) {}

    #[tauri::command]
    pub fn disconnect_java() {}

    #[tauri::command]
    pub async fn java_paste() -> Result<usize, String> {
        Err(NO.into())
    }

    #[tauri::command]
    pub async fn java_copy_text() -> Result<String, String> {
        Err(NO.into())
    }
}

