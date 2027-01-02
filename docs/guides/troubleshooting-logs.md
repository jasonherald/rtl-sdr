# Trace a fault with the log

SDR-RS always keeps a log file. If the receiver goes deaf at night, or the
scanner stops where it should not, the file is already there the next
morning. You don't have to start the app from a terminal.

## Find the file

Open **General** (`Ctrl+1`) and scroll to **Troubleshooting**. **Log files**
shows the folder, and its button opens it. By default this is
`~/.cache/sdr-rs/logs/`:

- `sdr-rs.log` is the one being written.
- `sdr-rs.1.log` to `sdr-rs.7.log` are older, and 7 is the oldest.
- `sdr-rs.lock` is empty. It keeps a second copy of the app out.

A file is full at 32 MiB, so all eight take 256 MiB at most. The app then
deletes the oldest. With **Detailed log** on and the fastest scan, this
keeps the last 14 hours. With it off it keeps more than a week of playing.

A restart deletes nothing. The new run goes on in the same file, and its
first line is `sdr-rs starting`. To find the run with the fault, look above
the last one of these.

Only your user can read the files. You can delete them or the folder at any
time, also while the app runs. The app notices within five seconds, and the
lines from before it does are lost too.

`logs` can be a link to a folder somewhere else. The access rights of that
folder then stay as they are. A log file itself cannot be a link.

## Record the details

Without the switch the file has the usual messages: starts, stops, tunes,
warnings and errors. Turn on **Detailed log** to also record levels,
squelch and each step of a scan. It takes effect at once, and stays on for
the next start. What happened before you turned it on is not there, so
turn it on and wait for the fault to return.

The details are the `debug` lines of the targets below. No other `debug`
line goes to the file.

## Know what each target is for

A line has the time in UTC, the level, the target, the message and the
values. A value's unit is in its name, as in `freq_hz` and `measured_db`.

| Target | What it tells |
| --- | --- |
| `diag::gate` | `gate transition`: a power, tone or voice squelch opens, closes, or starts or stops gating, with the level and the threshold. |
| `diag::health` | `receiver health`: levels, gain and lost samples every five seconds while playing, and at once when a level jumps. |
| `diag::scan` | All three scans: each `visit`, each change of `state` with its `reason`, `hop failed`, each `rotation`, and the start and stop. |
| `diag::source` | `source setting`: what was requested and what the receiver answered. Also lost and new `rtl_tcp` connections, and gaps in the USB stream. |
| `diag::decode` | `decoder summary`: counts for ACARS, Orbcomm, APT, LRPT, SSTV and WEFAX. Also the locks that ACARS and Orbcomm put on the receiver. |
| `diag::audio` | `audio summary`: what was lost on the way to the speaker and the transcription. Also the state of the audio stream. |
| `diag::command` | `command refused`: a command that the app did not carry out, and why. |

`suppressed` counts similar lines that were left out to keep the file small.
A line `lines are missing here` from `sdr_log` means that the disk was too
slow or full. `lost` says how many lines are not there.

## Answer common questions

Run these in the log folder. To include older files, name them first, as in
`sdr-rs.1.log sdr-rs.log`.

Why did the scanner stop, and on what channel?

```bash
grep -E 'diag::scan: (state|scan )' sdr-rs.log
```

Did the level of the receiver change?

```bash
grep 'diag::health' sdr-rs.log | grep 'reason="jump"'
```

Why did the squelch open?

```bash
grep 'diag::gate' sdr-rs.log
```

Did the receiver drop out, or did something stop it?

```bash
grep -E 'source (opened|closed)|diag::source' sdr-rs.log
```

What went wrong at all?

```bash
grep -E '^[^ ]+ +(WARN|ERROR) ' sdr-rs.log
```

Did the app crash? A line with `panic:` has the thread, the place in the
code and the message. A crash in a library that is not written in Rust
leaves no such line: the log then just ends.

```bash
grep ' panic: ' sdr-rs.log
```

## Send a part of it safely

Send only the minutes around the fault, not the whole file. The times are in
UTC:

```bash
awk '$1 >= "2027-01-02T03:10" && $1 < "2027-01-02T03:20"' \
  sdr-rs.1.log sdr-rs.log | sed "s/$USER/user/g" > part.log
```

Read `part.log` before you post it. The detailed lines have no keys,
passwords, coordinates or decoded text. Older messages can have these:

- The frequencies you listen to, and the names of bookmarks.
- Names and addresses of computers in your network, and of `rtl_tcp` servers
  and their clients.
- Paths with your user name. The command above replaces it.
- The serial number of a receiver.
- What the RadioReference server answered when a request failed.

A log from before this version, as you can have from a terminal, can also
have your coordinates, your ZIP code or your county.

## Use the terminal as before

`RUST_LOG` filters what the app writes to the standard output, and nothing
else. The log file ignores it, and the **Detailed log** switch does not
change the standard output. So a narrow `RUST_LOG` cannot leave you without
a file. To see the same details in a terminal:

```bash
RUST_LOG=info,diag=debug sdr-rs
```

If you need other `debug` lines in a file, redirect the standard output.

A filter that names a module misses lines that have moved to these targets:

| Line | Was in | Is in |
| --- | --- | --- |
| `auto-squelch gate transition`, now `gate transition` | `sdr_radio` | `diag::gate` |
| `ACARS engaged`, `ACARS disengaged`, `Orbcomm engaged`, `Orbcomm disengaged` | `sdr_core` | `diag::decode` |
| `WEFAX decoder state changed` | `sdr_core` | `diag::decode` |
| `set gain`, `set sample rate` and the like, now `source setting` | `sdr_core` | `diag::source` |
| Refusals in words of their own, now `command refused` | `sdr_core` | `diag::command` |
| `audio write`, now `audio write failed` | `sdr_core` | `diag::audio` |

## If there is no file

The app works without one. **Log files** in the General panel then says
`No log is being written`, and why. The app tries again every second. Once
the reason is gone, the log goes on, with up to 4096 lines from the time
between. The usual reasons:

- The disk is full.
- The app is not allowed to write to the folder.
- Something else has the place of the folder or of a log file, such as a
  link in the place of `sdr-rs.log`.
- Another copy of the app is using the log. This one has no file as long as
  the other runs.

With `RUST_LOG=warn` the standard output has the warning `the log file
cannot be written` too, once each time the trouble starts.

A crash of the app loses only the lines that were not handed to the system
yet, which are normally none or the last few. If the whole computer goes
down, the last five seconds can be missing.
