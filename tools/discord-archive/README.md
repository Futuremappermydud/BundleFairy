# Discord File Archive for Firefox

1. Open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on**, and select this folder’s `manifest.json` or the packaged ZIP. Repeat after restarting Firefox.
2. Open a channel on discord.com at the newest message and click **Discord File Archive** in the extensions menu.
3. Choose **Auto-scroll and download**. Leave the tab open. The popup can close. Reopen it to see progress or stop. Stop removes pending automatic downloads from the queue. Transfers already submitted to Firefox continue.
4. The extension scrolls upward from your current position until it sees no movement for about 12 seconds. Slow loading can cause an early stop. Check the oldest message and restart if needed. Switching channels stops the scan. You can also scroll manually and use the separate download button.
5. Look under your downloads folder in `Discord/<channel ID>/`. Each filename starts with its attachment ID. Very long names retain the last 55 characters. Check Firefox’s downloads panel for errors.

Collection only covers attachment links Discord renders in the main conversation for that channel. It skips common image extensions and MOV, MP4 and WebM by filename, regardless of case. Mislabeled files can slip through. It does not request message history, read tokens, or follow external file hosts. Only archive files you have permission to keep.

Switching channels or reloading clears the collected links. When starting or resuming, the extension checks Firefox download history for archive paths matching the channel and attachment IDs. It skips active transfers and completed files Firefox reports as present, including after a restart. Missing or interrupted files can download again. Clearing history, changing profiles, or moving files can cause repeat downloads. This check does not inspect file contents or restore your scroll position. For expired links, reload and scroll back to the message to collect a fresh link. Download in batches on long channels.

Run `node --test test.mjs` for synthetic tests. Package with `zip archive.zip manifest.json popup.html popup.js collect.js background.js`.
