// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
//
// Port additions (rscode): llrt 0.8.1-beta ships a subset of `fs/promises`, but the vscode.git
// family links the ESM namespace and needs these: `cp`/`realpath` (git's repository.js), and
// `readlink`/`unlink`/`utimes` (the `@vscode/fs-copyfile` dependency). Like copy_file.rs, they
// must be declaration-time exports because llrt routes `require('fs/promises')` through the ESM
// linker. Each is the smallest faithful form over tokio's fs primitives; `cp` recurses with
// Node's default (recursive) behavior — git's tree never passes `filter`/`preserveTimestamps`.
// `opendir` is declared for the same linker reason: `@vscode/fs-copyfile`'s cp.js statically
// imports it, and a missing named export fails the whole module link even when the function is
// never called. Its `Dir` is an eager snapshot of the entries (Node streams them — the named
// delta) with await-compatible sync `read()`/`next()` (`await` on a non-promise yields the
// value), which is all cp.js's `for await` needs.

use llrt_utils::result::ResultExt;
use rquickjs::{
    atom::PredefinedAtom, prelude::This, Class, Ctx, Exception, Object, Result, Value,
};

use crate::read_dir::Dirent;

pub async fn cp(ctx: Ctx<'_>, src: String, dest: String) -> Result<()> {
    let message = &["Can't copy \"", &src, "\" to \"", &dest, "\""].concat();
    cp_recursive(&src, &dest).await.or_throw_msg(&ctx, message)
}

fn cp_recursive<'a>(
    src: &'a str,
    dest: &'a str,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = std::io::Result<()>> + Send + 'a>> {
    Box::pin(async move {
        let meta = tokio::fs::symlink_metadata(src).await?;
        if meta.is_dir() {
            tokio::fs::create_dir_all(dest).await?;
            let mut entries = tokio::fs::read_dir(src).await?;
            while let Some(entry) = entries.next_entry().await? {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let child_src = format!("{}/{}", src.trim_end_matches('/'), name);
                let child_dest = format!("{}/{}", dest.trim_end_matches('/'), name);
                cp_recursive(&child_src, &child_dest).await?;
            }
            Ok(())
        } else {
            if let Some(parent) = std::path::Path::new(dest).parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            tokio::fs::copy(src, dest).await?;
            Ok(())
        }
    })
}

pub async fn realpath(ctx: Ctx<'_>, path: String) -> Result<String> {
    let message = &["Can't resolve realpath of \"", &path, "\""].concat();
    let resolved = tokio::fs::canonicalize(&path).await.or_throw_msg(&ctx, message)?;
    // The canonical path verbatim: Node's `fs.realpath` is `realpath(3)`, which on macOS resolves
    // `/tmp` to `/private/tmp` and reports that. Stripping `/private` is not canonicalization — it
    // would turn `/private` into an empty string and `/private/project` into `/project`, a different
    // location — so the resolved path is returned unchanged.
    Ok(resolved.to_string_lossy().to_string())
}

pub async fn readlink(ctx: Ctx<'_>, path: String) -> Result<String> {
    let message = &["Can't read link \"", &path, "\""].concat();
    let target = tokio::fs::read_link(&path).await.or_throw_msg(&ctx, message)?;
    Ok(target.to_string_lossy().to_string())
}

pub async fn unlink(ctx: Ctx<'_>, path: String) -> Result<()> {
    let message = &["Can't unlink \"", &path, "\""].concat();
    tokio::fs::remove_file(&path).await.or_throw_msg(&ctx, message)
}

// Port addition (rscode): the public `fs` module (FsModule) declares the sync half of Node's fs
// surface, and the vscode-api-tests tree calls `fs.unlinkSync`. Upstream llrt declares neither
// `unlink` nor `unlinkSync` on FsModule, so the shim's `sync.unlinkSync` reference resolved to
// undefined. `std::fs::remove_file` answers Node's semantics (ENOENT when missing, EISDIR/EPERM
// on a directory).
pub fn unlink_sync<'js>(ctx: Ctx<'js>, path: String) -> Result<()> {
    let message = &["Can't unlink \"", &path, "\""].concat();
    std::fs::remove_file(&path).or_throw_msg(&ctx, message)
}

pub async fn utimes(ctx: Ctx<'_>, path: String, _atime: f64, mtime: f64) -> Result<()> {
    // Node takes (atime, mtime); `tokio::fs::File::set_modified` covers mtime, which is all the
    // extension tree depends on (cp's timestamp restore). atime is left to the filesystem.
    let message = &["Can't set times on \"", &path, "\""].concat();
    // `Duration::from_secs_f64` panics on a negative, non-finite or overflowing value; reject those
    // as a JavaScript error instead of aborting the host.
    if !mtime.is_finite() || !(0.0..=4.0e18).contains(&mtime) {
        return Err(rquickjs::Exception::throw_range(
            &ctx,
            "mtime must be a finite, non-negative number of seconds",
        ));
    }
    let mtime = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(mtime);
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .await
        .or_throw_msg(&ctx, message)?;
    file.set_modified(mtime).await.or_throw_msg(&ctx, message)
}

/// `fs/promises.opendir`'s `Dir`. Entries are read eagerly at open time and served from the
/// snapshot; Node streams them from the kernel, so a directory mutated mid-iteration observes
/// differently — recorded in port/notes.md as the named delta. The `name`/`parentPath` instance
/// properties mirror `readdir`'s Dirent (read_dir.rs).
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct FsDir {
    #[qjs(skip_trace)]
    items: std::vec::IntoIter<(String, std::fs::Metadata)>,
    path: String,
    closed: bool,
}

impl FsDir {
    fn next_dirent<'js>(&mut self, ctx: &Ctx<'js>) -> Result<Option<Class<'js, Dirent>>> {
        if self.closed {
            return Err(Exception::throw_message(
                ctx,
                "ERR_DIR_CLOSED: Directory handle was closed",
            ));
        }
        match self.items.next() {
            Some((name, metadata)) => {
                let dirent = Class::instance(ctx.clone(), Dirent::new(metadata))?;
                dirent.set(PredefinedAtom::Name, name)?;
                dirent.set("parentPath", &self.path)?;
                Ok(Some(dirent))
            }
            None => {
                // Node closes the handle automatically when the iterator exhausts it.
                self.closed = true;
                Ok(None)
            }
        }
    }

    fn close_inner(&mut self) {
        self.closed = true;
        self.items = Vec::new().into_iter();
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl FsDir {
    #[qjs(get, enumerable)]
    pub fn path(&self) -> String {
        self.path.clone()
    }

    // Node's read()/close() return promises; sync methods are await-compatible (`await` on a
    // non-promise yields the value), and the eager snapshot means there is no I/O to defer.
    pub fn read<'js>(&mut self, ctx: Ctx<'js>) -> Result<Option<Class<'js, Dirent>>> {
        self.next_dirent(&ctx)
    }

    pub fn read_sync<'js>(&mut self, ctx: Ctx<'js>) -> Result<Option<Class<'js, Dirent>>> {
        self.next_dirent(&ctx)
    }

    pub fn close(&mut self) {
        self.close_inner();
    }

    pub fn close_sync(&mut self) {
        self.close_inner();
    }

    // The async-iterator half: `for await` desugars to Symbol.asyncIterator() + repeated
    // next() until {done: true}. cp.js (the consumer that forced this export) only iterates.
    pub fn next<'js>(&mut self, ctx: Ctx<'js>) -> Result<Object<'js>> {
        let result = Object::new(ctx.clone())?;
        match self.next_dirent(&ctx)? {
            Some(dirent) => {
                result.set("value", dirent)?;
                result.set("done", false)?;
            }
            None => {
                result.set("value", Value::new_undefined(ctx.clone()))?;
                result.set("done", true)?;
            }
        }
        Ok(result)
    }

    #[qjs(rename = PredefinedAtom::SymbolAsyncIterator)]
    pub fn async_iterator<'js>(this: This<Class<'js, Self>>) -> Result<Class<'js, Self>> {
        Ok(this.0)
    }
}

pub async fn opendir<'js>(ctx: Ctx<'js>, path: String) -> Result<Class<'js, FsDir>> {
    let message = &["Can't open directory \"", &path, "\""].concat();
    let mut entries = tokio::fs::read_dir(&path).await.or_throw_msg(&ctx, message)?;
    let mut items = Vec::new();
    while let Some(entry) = entries.next_entry().await.or_throw_msg(&ctx, message)? {
        let metadata = entry.metadata().await.or_throw_msg(&ctx, message)?;
        items.push((entry.file_name().to_string_lossy().into_owned(), metadata));
    }
    Class::instance(
        ctx.clone(),
        FsDir {
            items: items.into_iter(),
            path,
            closed: false,
        },
    )
}
