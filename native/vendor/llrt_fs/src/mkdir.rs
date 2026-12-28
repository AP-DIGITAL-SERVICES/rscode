// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use crate::chmod::{set_mode, set_mode_sync};

use llrt_path::resolve_path;
use llrt_utils::result::ResultExt;
use rand::RngExt;
use rquickjs::{function::Opt, Ctx, Object, Result};
use tokio::fs;

pub async fn mkdir<'js>(ctx: Ctx<'js>, path: String, options: Opt<Object<'js>>) -> Result<String> {
    let (recursive, mode, path) = get_params(&path, options)?;

    if recursive {
        fs::create_dir_all(&path).await
    } else {
        fs::create_dir(&path).await
    }
    .or_throw_msg(&ctx, &["Can't create dir \"", &path, "\""].concat())?;

    set_mode(ctx, &path, mode).await?;

    Ok(path)
}

pub fn mkdir_sync<'js>(ctx: Ctx<'js>, path: String, options: Opt<Object<'js>>) -> Result<String> {
    let (recursive, mode, path) = get_params(&path, options)?;

    if recursive {
        std::fs::create_dir_all(&path)
    } else {
        std::fs::create_dir(&path)
    }
    .or_throw_msg(&ctx, &["Can't create dir \"", &path, "\""].concat())?;

    set_mode_sync(ctx, &path, mode)?;

    Ok(path)
}

fn get_params(path: &str, options: Opt<Object>) -> Result<(bool, u32, String)> {
    let mut recursive = false;
    let mut mode = 0o777;

    if let Some(options) = options.0 {
        recursive = options.get("recursive").unwrap_or_default();
        mode = options.get("mode").unwrap_or(0o777);
    }
    let path = resolve_path([path])?;
    Ok((recursive, mode, path))
}

const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

fn random_chars(len: usize) -> String {
    let mut bytes = vec![0u8; len];
    rand::rng().fill(&mut bytes);
    bytes
        .iter()
        .map(|&byte| {
            let idx = (byte as usize) % CHARS.len();
            CHARS[idx] as char
        })
        .collect::<String>()
}

pub async fn mkdtemp(_ctx: Ctx<'_>, prefix: String) -> Result<String> {
    let mut builder = fs::DirBuilder::new();
    // Node's `mkdtemp` creates a private 0o700 directory; the default umask-derived mode would leave
    // it readable by every local user.
    #[cfg(unix)]
    builder.mode(0o700);
    for _ in 0..64 {
        // The six characters are appended with no separator (`/tmp/xa1B2c3`), not `prefix,XXXXXX`.
        let path = [prefix.as_str(), random_chars(6).as_str()].concat();
        // Exclusive creation: a name collision is retried, an existing path is never reused.
        match builder.create(&path).await {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(rquickjs::Error::new_from_js_message("fs", "mkdtemp", error.to_string())),
        }
    }
    Err(rquickjs::Error::new_from_js_message(
        "fs",
        "mkdtemp",
        "unable to create a unique temporary directory".to_string(),
    ))
}

pub fn mkdtemp_sync(_ctx: Ctx<'_>, prefix: String) -> Result<String> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    for _ in 0..64 {
        let path = [prefix.as_str(), random_chars(6).as_str()].concat();
        match builder.create(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(rquickjs::Error::new_from_js_message("fs", "mkdtempSync", error.to_string())),
        }
    }
    Err(rquickjs::Error::new_from_js_message(
        "fs",
        "mkdtempSync",
        "unable to create a unique temporary directory".to_string(),
    ))
}
