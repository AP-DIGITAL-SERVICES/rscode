# CFactory Remote - SSH

First-party fork of [Open Remote - SSH](https://github.com/jeanp413/open-remote-ssh), shipped as a **built-in** in CFactory IDE (`cfly.open-remote-ssh`).

Connects CFactory IDE to remote hosts over SSH and installs the CFactory Remote Extension Host (`cfactory-ide-server`) from:

`https://ide-downloads.cfly.ai/ide/reh/${commit}/cfactory-reh-${os}-${arch}.tar.gz`

See [UPSTREAM.md](https://github.com/AP-DIGITAL-SERVICES/cfly-factory/blob/HEAD/UPSTREAM.md) for the pin and sync notes.

## Build

```sh
bun script/package.ts
# → out/cfly-open-remote-ssh.vsix
```

Uses npm (not bun) inside this package because of the `ssh2` git dependency and webpack toolchain.
