# Windows host tooling (PowerShell + adb) — on demand

Load when driving Android devices or building bots from a Windows host. Each item below cost real time in a past session.

| Symptom | Cause | Do instead |
| --- | --- | --- |
| Corrupt PNG from `adb exec-out screencap -p > x.png` | PowerShell re-encodes native stdout when redirecting it | `adb shell screencap -p /sdcard/x.png` then `adb pull`; or capture bytes in code (`Command::output`, `subprocess.run(capture_output=True)`) |
| Device-side helper sees `ï»¿CMD` / "unknown command" | Text piped from PowerShell to adb starts with a UTF-8 BOM | Strip U+FEFF on the device side after decoding as UTF-8, or write BOM-free files |
| `su -c '...'` breaks or runs the wrong command | Quotes pass through PowerShell, adb and `sh` | Push a small `.sh` script and run it as root, or hex-encode arguments (template `MemScan`) |
| Native stderr lines wrapped or turned into ErrorRecords | PowerShell 5.1 redirection of native stderr | `cmd /c "exe args 2> log.txt"` |
| `cargo build --release` fails with "Access is denied" | A running bot exe locks `target/release` | Stop the bot first |
| Files get a BOM or UTF-8 mojibake | `Get-Content -Raw \| Set-Content -Encoding utf8` / `Out-File` in PowerShell 5.1 | Never rewrite source files with `Get-Content`/`Set-Content`; use the Edit tool or `[IO.File]::WriteAllText(p, s, (New-Object Text.UTF8Encoding $false))` |
| `git commit -m` breaks on quotes; chained tag/push runs on previous commit | PowerShell 5.1 argument quoting + `;` continues after a failed command | Pass commit messages via `git commit -F <file>` and guard every chained release/push step with `if ($?) { ... }` (or check `$LASTEXITCODE`) |
| Downloaded zip/asset fails its SHA-256 check | `gh api ... > f.zip` / `Out-File` re-encode binary stdout as text; `Start-Process curl.exe -ArgumentList` splits `-H "Authorization: Bearer ..."` at spaces | Run `curl.exe -sSL -H "..." -o <file> <url>` directly (or `gh release download`); compare size, retry once, then judge the hash |
| `--jq` / JSON argument "unterminated string" or wrong filter | PowerShell 5.1 drops embedded `"` when passing arguments to native exes | Avoid `"` inside native args: pipe `--json` output to `ConvertFrom-Json` and filter in PowerShell |
| `ConvertFrom-Json` + `Where-Object` matches nothing | PowerShell 5.1 emits a JSON array as one pipeline object | `$x = ... \| ConvertFrom-Json; $x \| Where-Object {...}` (assign first), or wrap in `@(...)` |
| No clean way to Ctrl+C a background daemon | `Stop-Process` kills without the console control event, so cleanup handlers never run | Start it with `Start-Process -WindowStyle Hidden`, then from a separate `powershell.exe` call `FreeConsole`, `AttachConsole(pid)`, `SetConsoleCtrlHandler(null, true)` and `GenerateConsoleCtrlEvent(0, 0)` |
| Non-ASCII string literal compiles to garbage (javac) | javac reads source with the ANSI codepage (cp1252) | Pass `-encoding UTF-8`; prefer `(char) 0xFEFF`-style escapes |
| Relative path resolves elsewhere | .NET APIs use the process cwd, not PowerShell's `$PWD` | Pass absolute paths (`"$PWD\file"`) |
| Pixel prototype takes minutes | Pure-Python loops over full frames | Prototype on crops, or write it in Rust with fixture tests |

Run live sessions with an explicit timeout (`run_check.py --timeout` or the harness timeout) and diagnose from the flushed stderr log and `artifacts/unknown/`, not by polling the screen.
