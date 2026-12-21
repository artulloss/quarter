# Changelog

Each release's section here becomes its GitHub release notes and the message
of its commit in the public repository (scripts/release.sh). Keep each bullet
on one line: GitHub shows line breaks in release notes as they are.

## 0.4.0

- Review Time suggestions can be applied, dismissed for good, or rejected, which stops Quarter from making that match again. ⌘Z undoes each.
- Review Time suggestions can be turned off in Settings › Context. The activity timeline and what Quarter learns from it stay on.
- Settings uses new dropdowns, switches and tabs. Choices can be clicked, not only stepped through with the keyboard.
- CSV export picks its dates from a range calendar with presets.
- The email window has a task list dropdown, file checkboxes and a calendar for the due date.
- Text fields undo and redo a word at a time.
- The palette lists an Undo Exclude command for each excluded app, site or workspace.
- Clearing activity history from the palette now asks for confirmation first.

## 0.3.0

- Context awareness: Quarter can learn which apps, sites and folders belong to which project. What it learns stays on your Mac. Off by default; turn it on in Settings › Context.
- Smart ordering: the picker can put the tasks you're likely working on first. Pin a match, or mark it "not this".
- Review Time suggests entries for time that looks untracked or filed under the wrong project.
- Reminder to start tracking: when you work for a few minutes without a timer, a notification suggests the task and can start it from when you began. Off by default; turn it on in Settings › Context.
- Reminder to switch: when you work on another project than the one being tracked, a notification can switch the timer from when you changed. "Undo Switch" in the picker takes it back. A separate setting, off by default, in Settings › Context.
- A button on each reminder forgets the association that led to the suggestion, or unpins it if it is pinned.
- Times show as AM/PM by default. Switch to 24-hour in Settings › Time › Show times as.
- Smart matching: when Quarter can't tell what you're working on, it keeps your last project for up to 3 minutes. On with context awareness; turn it off in Settings › Context.
- Folders named public, src or app are recognized by the project they belong to.
- Quarter shows a Dock icon while a window is open, so minimized windows can be restored.
- Choosing an open window from the menu bar brings it to the front.

## 0.2.0

- Billable and non-billable time. Each entry starts as its Teamwork task's default (the task list's setting, else the project's). Press B in Review Time to switch it, for example for an internal meeting.
- Non-billable time shows struck through and is left out of the billable totals for each day and week.
- Changing whether a submitted entry is billable updates it in Teamwork.
- CSV time log exports have a new `billable` column.

## 0.1.0

- First public release.
