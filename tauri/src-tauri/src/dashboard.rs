//! Script-free UI over the private `lts://` WebView protocol.
//!
//! The pages themselves live in [`crate::ui`]; this is the protocol handler registered in
//! `lib.rs`. Contract kept from the first dashboard: `/status` renders, `/stop` only pauses
//! work, unknown paths 404, and no workload ever starts from a page load.
use tauri::http::{Request, Response};

pub fn respond<R: tauri::Runtime>(app: &tauri::AppHandle<R>, request: Request<Vec<u8>>) -> Response<Vec<u8>> {
    crate::ui::respond(app, request)
}
