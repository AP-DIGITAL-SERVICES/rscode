// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Port addition (rscode): llrt 0.8.1-beta ships no `copyFile` on either the promise or the sync
// surface, but vscode.git's repository.js imports it from `fs/promises`, and llrt routes that
// require through the ESM linker — which only sees declaration-time exports. Implemented here so
// the export can be declared natively. `mode` honors COPYFILE_EXCL (the one flag the extension
// test tree uses); other mode bits are accepted and ignored, matching Node's permissive surface.

use llrt_utils::result::ResultExt;
use rquickjs::{function::Opt, Ctx, Result};

// Node's fs.constants.COPYFILE_EXCL, from the shared constants table so the two cannot drift.
use crate::CONSTANT_COPYFILE_EXCL as COPYFILE_EXCL;

/// Whether the destination *entry* exists, following no symlink. `Path::exists()` follows the link,
/// so a dangling symlink at `dest` would read as absent and `COPYFILE_EXCL` would then follow it and
/// create its target instead of rejecting the existing entry (Node returns `EEXIST`).
fn destination_exists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn check_exclusive(dest: &str, mode: Option<u32>) -> std::io::Result<()> {
    if mode.unwrap_or(0) & COPYFILE_EXCL != 0 && destination_exists(dest) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "File exists",
        ));
    }
    Ok(())
}

pub async fn copy_file(ctx: Ctx<'_>, src: String, dest: String, mode: Opt<u32>) -> Result<()> {
    let copy_error_message = &["Can't copy file \"", &src, "\" to \"", &dest, "\""].concat();
    check_exclusive(&dest, mode.0).or_throw_msg(&ctx, copy_error_message)?;
    tokio::fs::copy(&src, &dest)
        .await
        .or_throw_msg(&ctx, copy_error_message)?;
    Ok(())
}

pub fn copy_file_sync(ctx: Ctx<'_>, src: String, dest: String, mode: Opt<u32>) -> Result<()> {
    let copy_error_message = &["Can't copy file \"", &src, "\" to \"", &dest, "\""].concat();
    check_exclusive(&dest, mode.0).or_throw_msg(&ctx, copy_error_message)?;
    std::fs::copy(&src, &dest).or_throw_msg(&ctx, copy_error_message)?;
    Ok(())
}
