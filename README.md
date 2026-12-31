# Quarter

**A keyboard-first time tracker that lives in your macOS menu bar.**

Press **⌘⇧Space**, type a few letters of a task, hit **↵**. You're tracking.
Quarter syncs with [Teamwork](https://www.teamwork.com), works offline, and
lets you review and fix your day before anything is submitted.

Native and fast: built in Rust with
[GPUI](https://www.gpui.rs). It typically opens in
under 45 ms and responds to keystrokes in under 5 ms.

[**Download**](https://github.com/artulloss/quarter/releases/latest/download/Quarter.dmg) ·
[Try the web demo](https://quarter.artulloss.dev)

![Quarter: start a timer from the keyboard, then review and submit the day](assets/demo.gif)

## Features

- **Start a timer from anywhere.** A global hotkey opens a fuzzy search over
  your tasks, projects and clients. Create a task right from the search box.
- **Never lose time.** Sleep pauses the timer, wake resumes it, and a crash
  or restart picks up where you left off.
- **Review before you submit.** Each entry keeps its actual time, a rounded
  time (nearest 15 minutes by default) and an optional billable override.
  Submissions survive network failures and never log the same time twice.
- **Add and move time by hand.** Add an entry that was never tracked, edit
  start, end or duration, or drag entries on a day timeline. What the timer
  recorded is kept.
- **Fix your day in plain English** (optional AI). "I took lunch 12:10–12:55",
  "merge the two design entries". Quarter shows a preview, as a
  list or the day before and after, and changes nothing until you apply it.
  Every edit can be undone.
- **Tasks from email.** Drag a message out of Mail and Quarter fills in the
  task, attachments included, and suggests the project.
- **Comment on and complete tasks** without opening a browser.
- **Context awareness** (beta, off by default). Quarter learns which apps, sites
  and folders belong to which project. It puts likely tasks first, points out
  untracked time and can remind you to start or switch the timer. What it
  learns stays on your Mac; see [Privacy](#privacy).
- **Updates itself** from GitHub Releases and checks the new build's signature
  first.

## Install

1. Download [Quarter.dmg](https://github.com/artulloss/quarter/releases/latest/download/Quarter.dmg),
   open it, and drag **Quarter** to Applications.
2. Open it. A **Q** appears in the menu bar, and a setup window opens.
3. Follow the setup window. For Teamwork, enter your site (`yourcompany` or
   `yourcompany.eu.teamwork.com`) and your API key (Teamwork: avatar › Edit my
   details › API & Mobile). Change anything later with **⌘,**.

Requires macOS on Apple Silicon. Without Teamwork, Quarter tracks time against
projects and tasks saved on your Mac.

## Keyboard

| Where | Key | Action |
|---|---|---|
| Anywhere | **⌘⇧Space** | Open the task picker |
| Picker | type | Search tasks, projects and clients (`@` = projects only) |
| | **↵** | Start tracking (on a project: open it) |
| | **⇥** | Open a project's tasks; type a name to create one |
| | **⌘.** | Stop the timer |
| | **⌘I** | Open the task: comments, files, complete |
| | **⌘Y** | Review Time |
| | **⌘⇧E** | New task from email |
| | `>` | Commands, such as Add Time Entry |
| | **⌘,** | Settings |
| Review Time | **↵** | Edit start, end, duration (`1:15`, `75m`, `1.25`), billable, note, and project or task (Change task…); resolve a conflict |
| | **C** | Add a time entry |
| | **V** | Switch between table and timeline |
| | **B** | Billable / non-billable |
| | **S** / **⇧S** | Submit entry / submit all drafts |
| | **/** | Ask AI to fix the day |
| | **⌘D** | In the AI chat: check the day for likely mistakes, with up to three fixes to tick |
| | **⇧⌘M** | In the AI chat: show all of a long reply |
| | **⌘[** / **⌘]** | Previous / next changed day in a week's timeline preview |
| | **⌘⇧E** | Export time logs as CSV |
| | **⌘Z** / **⇧⌘Z** | Undo / redo the last merge, consolidation, change of task or AI edit, also after it was submitted; timeline changes first |
| Timeline | double-click or drag | Add an entry on empty time |
| | drag an entry or its edge | Move it, or change its start or end (**⌥**: to the minute) |
| | **←** **→** or **H** **L** | Previous / next day |
| | **⌥↑** / **⌥↓** | Move the entry earlier / later |
| | **⌥⇧↑** / **⌥⇧↓** | End earlier / later |
| | **⌘⌥↑** / **⌘⌥↓** | Start earlier / later |
| | **⌘S** / **esc** | Save / discard changed times |

## AI (optional)

AI is off until you choose a provider in **Settings › AI**: sign in with your
ChatGPT account (Plus or Pro), or use an OpenAI API key. Credentials stay in
the macOS Keychain. Requests contain only what the feature needs and are sent
with `store: false`.

## Privacy

Your data lives on your Mac in
`~/Library/Application Support/Quarter/quarter.db`. Quarter only talks to
Teamwork, GitHub (update checks, which you can turn off) and, if you turn it
on, the AI provider you chose.

**Context awareness** (beta, Settings › Context) is off until you turn it on. It
notes the app in front, the site of the browser's active tab (Safari and
Chromium browsers) and the folder name open in your editor or terminal, so the
picker can put the tasks you are working on first (Smart ordering) and Review
Time can point out untracked time. On a Teamwork task's page it reads the task's
number from the address and suggests that task; one it does not have yet is
looked up in Teamwork. It reads no page contents, keystrokes, clipboard or screen, skips
private windows and anything you exclude. What it notes and learns never leaves
your Mac, and it never starts or stops a timer. Pause it from the picker (`>`), and forget or pin
what it learned in Settings. Project learning also uses tracked activity while
the timeline is enabled. Forget ignores earlier activity for learning while
keeping it for Review Time.

## Syncing

Time logged or changed in Teamwork is read back when you open Review Time,
change week, ask AI to edit a day, and during periodic sync. Changes to different
fields combine; conflicting changes wait for your choice in the table or
timeline (↵). Entries logged without a task or start time are left out. Syncing
never changes the running timer.

## Building from source

```sh
xcodebuild -downloadComponent MetalToolchain   # once, on Xcode 26
cargo run -p quarter
```

## License

[MIT](LICENSE). Vendored crates in `vendor/` keep their own licenses (GPUI is
Apache-2.0).
