# CFactory Remote - WSL

First-party fork of [Open Remote - WSL](https://github.com/jeanp413/open-remote-wsl), shipped as a **built-in** in CFactory IDE (`cfly.open-remote-wsl`).

On Windows, `cfactory-ide .` from a WSL shell resolves through this extension (same role as Microsoft Remote - WSL in VS Code).

See [UPSTREAM.md](https://github.com/AP-DIGITAL-SERVICES/cfly-factory/blob/HEAD/UPSTREAM.md) for the pin and sync notes.

## Build

```sh
bun script/package.ts
# → out/cfly-open-remote-wsl.vsix
```
