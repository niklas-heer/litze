# Review agent work in Litze Desktop

Open the search panel and API together. Leave the shortcuts agent alone.
When the API changes again, you can still see the exact version you tried
and bring it back to your checkout.

## Download preview 3

Choose your platform. Each archive contains Litze Desktop and the matching
`litze` command. You need Git and a graphical desktop. You can start a
session without installing Rust.

| Download | Requirements |
| --- | --- |
| [Linux x86_64 (.tar.gz)](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.3/litze-0.1.0-preview.3-linux-x86_64.tar.gz) | glibc 2.35 or newer, Vulkan, fontconfig, xkbcommon and a Wayland or X11 desktop. X11 also needs libxkbcommon-x11 |
| [macOS Apple Silicon (.zip)](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.3/Litze-0.1.0-preview.3-macos-arm64.zip) | macOS 14 or newer on an Apple Silicon Mac |

Download [SHA256SUMS](https://github.com/niklas-heer/litze/releases/download/v0.1.0-preview.3/SHA256SUMS)
to the same folder as your archive. Run the commands for your platform
from that folder. Stop if the checksum fails.

### Linux

The app needs Vulkan graphics drivers, fontconfig and xkbcommon. Under
X11 it also needs libxkbcommon-x11. On Debian and Ubuntu, install
`libvulkan1`, `libfontconfig1`, `libxkbcommon0` and
`libxkbcommon-x11-0`. Most desktop installations include them.

```sh
grep ' litze-0.1.0-preview.3-linux-x86_64.tar.gz$' SHA256SUMS | sha256sum -c -
```

Extract the archive in a directory that doesn’t already contain a
`Litze` folder. Put the entire folder where you want to keep it.

```sh
tar -xzf litze-0.1.0-preview.3-linux-x86_64.tar.gz
cd Litze
./litze --version
./litze-desktop
```

To add Litze to your application menu, run `./install-menu-entry.sh` from
the final folder. It only changes your user account. Run it again if you
move the folder. To remove the shortcut, run `./install-menu-entry.sh --remove`.

### macOS

This preview has an ad hoc signature and hasn’t been notarized by Apple.
macOS may block it on first launch. If you verified the checksum below,
[Apple’s guide](https://support.apple.com/en-us/102445) explains how to
open an app from an unknown developer. You can also
[build from source](#run-the-three-agent-demo).

```sh
grep ' Litze-0.1.0-preview.3-macos-arm64.zip$' SHA256SUMS | shasum -a 256 -c -
```

Double-click the ZIP in Finder, drag **Litze.app** to **Applications**
and open it. Run `git --version` in Terminal to check that Git is
available. You can run the included CLI directly.

```sh
/Applications/Litze.app/Contents/MacOS/litze --version
```

### Start a session

Choose **New session** to [use your own project](#use-your-own-project).
Keep the two executables together. To run the commands in the
[agent guide](agents.md), put the Linux `Litze` folder or
`/Applications/Litze.app/Contents/MacOS` on your PATH.
Check that `litze --version` prints `litze 0.1.0-preview.3`.
If you previously set `LITZE_BIN` for development, unset it before launch
so Desktop uses its bundled CLI.

Keep your sessions outside the installation folder. Save important drafts
in Git before upgrading. Keep the original build to finish existing sessions.

## Run the three-agent demo

This optional demo builds from source. Use Git, Rust and
[mise](https://mise.jdx.dev/) on Linux or macOS.
The app needs a graphical desktop. The first build also downloads and
compiles Rune and its graphics dependencies.

```sh
git clone --branch v0.1.0-preview.3 https://github.com/niklas-heer/litze.git
cd litze
mise run desktop-demo
```

The demo builds and runs a search app in a temporary Git repository.
Look for **Merged src/main.rs**. Both agents edited the same line.
The highlighted changes show the API agent’s limit of two results
and the UI agent’s choice to display the icon.
Open the **first** review. Its files include an icon from a second
repository. Click **1 file borrowed** to copy the original path, commit
and destination. **api changed since** means the API agent already wrote
another draft. The patch still shows the version that ran.

1. Click **Open folder** next to the review to inspect the combined app.
2. Select **api** and **ui**, add the icon from `../design-system` at
   `icons/search.svg` with destination `assets/search.svg`, and freeze a
   review named `second`. Compare the two reviews with Alt+Up and Alt+Down.
3. Choose **first**, then **Apply to working tree**. Check the destination
   in the confirmation. Press Escape to cancel or confirm to write the files.
   Git still shows them as unstaged changes.

Closing the demo removes both temporary projects, the reviews and the
agent directories. Keep your own work outside the demo.

## Spot a one-letter edit

In the demo, select just **shortcuts** and freeze it as `keys`. Open the
review. Look for the highlighted `F` and `K` inside the shortcut hint.
You can see that the agent changed the label while the binding still
needs work. Keep that draft separate from the panel.

Litze highlights matching blocks of removed and added lines. A large
rewrite may show only line colours. For exact positions or invisible
characters, use [the text diff commands](agents.md#see-the-exact-text-that-changed).

## Use your own project

Open Litze Desktop or run `mise run desktop` from a source checkout.
Start with a
small Git project you trust. Choose **New session**, paste the absolute
path to your project root and give each agent a name. Litze suggests a
new folder next to the project. Each agent gets a copy of the committed
files at HEAD. Your local edits stay in your checkout.

Use **Copy path** on an agent to point your coding tool at its directory.
You start the agents yourself. Choose **Refresh** or press F5 to rescan.
An overlap warning means two agents edited the same path. Freeze the
review to [combine independent edits](agents.md#combine-edits-on-the-same-line).
If both change the same setting differently, Litze stops before saving.
Ask one agent to revise the setting or select just one of them.

Pause the agents you picked until the review appears. Then let them keep
editing while you run your usual build and tests in the review folder.
Keep the checkout still during apply. Litze checks the frozen identity,
HEAD, affected files and Git index again before writing.

The import form takes one file from the other project’s committed HEAD.
Relative repository paths start at your original project. Use
[`litze try --from`](agents.md#bring-in-a-file-from-another-repository)
for several files.

## Continue tomorrow

From **Open session**, paste a session path or pick a recent one.
**Forget** removes the shortcut and leaves the files in place. The
chooser saves up to eight paths in `$XDG_STATE_HOME/litze/recent-sessions`
or `~/.local/state/litze/recent-sessions`.

After committing, refresh the session. **Continue on the new commit**
lets you name a new sibling folder. List any reviews you committed,
separated by spaces. Pause all agents and create the next session.
Point each agent at its new directory. You can reopen the old session
to inspect earlier reviews.

If apply stopped halfway through, open the pending review and check the
patch. **Recover interrupted apply** finishes only the remaining files.
Read [the recovery rules](agents.md#finish-an-interrupted-apply) before
changing any affected file.

## What to plan for

- Each agent and review uses a full project copy. Refresh scans the
  files on disk. Follow the [workspace limits](agents.md#what-to-plan-for).
- Diff rows shorten long lines. **Copy patch** gives you the full patch.
  Use `litze diff SESSION REVIEW` in a terminal for non-UTF-8 patches
  and patches over 8 MiB or 100,000 lines. A failed diff or status read
  blocks applying from the window.
- Run `mise run desktop-check` to test the client against the matching
  CLI in temporary repositories. The rendered interaction test uses
  Rune’s headless graphics backend.
