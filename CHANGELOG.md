# Changelog

Each release's section here becomes its GitHub release notes and the message
of its commit in the public repository (scripts/release.sh). Keep each bullet
on one line: GitHub shows line breaks in release notes as they are.

## 0.7.1

- Removed “Check my day” (⌘D) from the AI chat of Review Time: it rarely found anything the table or timeline didn’t already show. Asking AI to change your time works as before, with extra fixes to tick.
- The AI in Review Time answers in a sentence or two of simple English that say what it changed; the preview shows the details. The More button (⇧⌘M) for long answers is gone.
- The view Review Time opens in, set in Settings, is now on the left of its Table and Timeline selector.

## 0.7.0

- The AI chat in Review Time can edit a whole week: ask it to move time to another day or to correct entries across the week. It starts with the day on screen and sends the week only when your request needs it, and says so. The preview lists only what changes; one Apply and one ⌘Z cover it all.
- “Check my day” (⌘D) in the AI chat of Review Time looks for likely mistakes, such as AM/PM mix-ups and overlong entries, and offers at most three fixes for you to tick, each showing the old and new value. Your day stays in view until you tick one.
- The preview of an edit in Review Time shows the right times on days when the clocks change.
- The AI in Review Time can offer up to three extra fixes under its answer; tick the ones you want with the mouse or ⌘1–⌘3, and Apply saves them as one edit. A long answer is cut to two lines; More (⇧⌘M) shows the rest.
- The AI in Review Time knows which entry is selected, so you can say “this” or “it”.
- The AI chat in Review Time stays open after Apply, ready for the next request; esc closes it, and M works while it is open. What you typed and didn’t send is there when you open it again.
- An AI edit in Review Time is no longer saved over the running timer, also one started on a later day or while the preview was shown.
- While a preview is shown in Review Time, keys such as ↵ and ⌫ no longer act on the entry hidden behind it, and the AI chat’s ⌘ keys work after clicking the preview too.
- Answering a question from the AI in Review Time is no longer lost when you press Apply: what you typed is sent first, and the preview is updated for you to apply.
- A What’s New window opens once after updating Quarter, with the release notes bundled in the app.
- Change the project and task of an existing entry in Review Time: open it with ↵ and choose Change task…. The picker fetches current tasks from Teamwork each time. It is saved with the other fields, and ⌘Z undoes it.
- Time logged or changed in Teamwork now appears in Quarter. Changes to different fields combine; conflicting edits wait for you to choose in Review Time, in the table or timeline. The running timer keeps going.
- Quarter checks an entry before updating or deleting it, and keeps merged-away entries waiting until their time is accounted for. Undo and stale previews leave changes from Teamwork alone.
- With context awareness and the Smart task order on, Quarter recognizes a Teamwork task by its page: open the task in your browser and the Task Picker puts it on top, without learning it first. It stays suggested for up to 3 minutes after you switch to another app.
- Reminders use it too: they name the task whose page you had open and can start it from when you began. The reminder to switch also covers another task of the project you're tracking.
- Add time you didn't track: press C in Review Time, click Add, or choose Add Time Entry from the Task Picker (type >).
- Editing an entry in Review Time now changes its start, end and duration too. What the timer recorded is kept.
- Review Time has a day timeline (press V): drag entries to move them or their edges to resize them, drag or double-click empty time to add one, then save with ⌘S. A submitted entry is updated in your time tracker, not logged again.
- Preview an AI edit or a merge side by side: switch Review Time to Timeline to see the day before and after, with what changed on each entry. The list of changes is still there in Table.
- Click the week in Review Time, or the day in its timeline, to pick another one from a calendar. Days with entries have a dot, and a button below goes back to this week or today.
- Scrolling the table in Review Time keeps the day you're looking at, with its totals, at the top.
- The Task Picker, Review Time, task comments, Settings, setup and New Task from Email now have scroll bars. They follow your Mac's "Show scroll bars" setting.
- Asking AI to change a day in Review Time first gets the latest tasks from Teamwork, so a task you just created, renamed or closed there is known. If Teamwork can't be reached, it says so and uses the saved tasks.

## 0.6.0

- Setup now asks whether to show times as 12-hour (2:30 PM) or 24-hour (14:30), and starts with what your Mac uses.
- Editing an entry in Review Time now has a Billable checkbox next to its time and description.
- Entries on local projects can be marked non-billable too, with B, the More menu or the new checkbox.
- A local task remembers whether it is billable: new entries start with your last choice, and earlier ones stay as they were.
- The day headers in Review Time no longer count local entries as left to submit.
- Moving a submitted entry to another time with AI now updates it in your time tracker. Before, the new time was logged as a second entry and the old one deleted separately, so the time could be counted twice.
- Everything in Review Time can now be done with the mouse: the keys in the footer are buttons, and More next to them lists the rest. The footer shows long messages in full.
- ⇧⌘E in Review Time opens the CSV export. Change the key in Settings › Shortcuts.
- A decimal without a unit now means hours when you type a duration: 1.25 is 1:15. Whole numbers still mean minutes.
- Settings asks before closing with unsaved changes, also when you quit Quarter or restart it to update.
- VoiceOver reads Quarter's lists, buttons, fields and messages, and never what is typed in an API key field.
- VoiceOver reads the projects you can pick in New Task from Email, which one you picked, the files as you move through them, and messages such as a missing project.
- Moving through New Task from Email, Settings and setup with the keyboard or VoiceOver now scrolls to the control you are at.
- Text is easier to read in light and dark mode, also in the Task Picker over a bright or busy wallpaper.
- The Settings window can be resized, and Review Time keeps what is left to submit in view when it is narrow.
- Setup steps, the settings a switch opens, the shortcut keys in setup and "Thinking…" now move gently, unless Reduce Motion is on.
- Quarter now downloads as a disk image: open Quarter.dmg and drag Quarter to Applications. Installed copies keep updating themselves.

## 0.5.0

- When rounding is always up, short consecutive entries in the same project that fit in one rounding interval are now billed together on the latest task: 6 and 7 minutes make one 15-minute entry, not two. ⌘Z in Review Time undoes it, and Settings › Time turns it off.
- A setup window at first launch: choose where your tasks come from, check the Teamwork connection, set rounding, and optionally turn on AI and context awareness. If you already use Quarter it opens once after updating, and Skip Setup leaves everything as it is. Open it again from Settings › General.
- Undo in Review Time now works after a merge or AI edit was submitted: the original entries come back and your time tracker is updated to match, without duplicates.
- ⇧⌘Z in Review Time redoes the edit you just undid.
- Review Time only offers to merge entries that belong together: consecutive entries of one task whose tracked or rounded times are at most half the rounding interval apart. Separate sessions of the same task are left alone.
- AI time edits no longer leave an extra entry of a few seconds when a change runs up to the end of an entry.
- The web demo no longer crashes when opening windows such as Review Time or Settings.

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
