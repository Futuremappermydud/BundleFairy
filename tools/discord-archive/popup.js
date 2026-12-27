const hint = document.querySelector('#hint');
const list = document.querySelector('ul');
const button = document.querySelector('#manual');

async function openArchive() {
  const [tab] = await browser.tabs.query({active: true, currentWindow: true});
  if (!/^https:\/\/(?:(?:ptb|canary)\.)?discord\.com\/channels\//.test(tab.url)) {
    hint.textContent = 'Open a Discord channel in Firefox, then click the extension again.';
    return;
  }
  const [result] = await browser.tabs.executeScript(tab.id, {file: 'collect.js'});
  if (!result) {
    hint.textContent = 'Select a channel or conversation first.';
    return;
  }
  const auto = document.querySelector('#auto');
  const channel = result.channel;
  document.querySelector('#folder').textContent = 'Downloads/Discord/' + channel + '/';
  const background = await browser.runtime.getBackgroundPage();
  let files, running;
  async function checkHistory() {
    hint.textContent = 'Checking previous downloads…';
    try {
      await background.refreshArchive(channel);
      return true;
    } catch {
      hint.textContent = 'Could not check Firefox download history. Reopen the extension to retry.';
      return false;
    }
  }
  if (!result.running && !await checkHistory()) return;
  function render(snapshot) {
    if (!snapshot || snapshot.channel !== channel) {
      window.close();
      return;
    }
    running = snapshot.running;
    files = snapshot.files;
    hint.textContent = snapshot.note;
    auto.hidden = false;
    auto.textContent = snapshot.running ? 'Stop auto-download' : 'Auto-scroll and download';
    const counts = {ready: 0, failed: 0, saved: 0};
    const rows = [];
    for (const file of files) {
      const status = background.archiveStatus(file.id);
      if (status in counts) counts[status]++;
      const row = document.createElement('li');
      const label = document.createElement('span');
      label.textContent = file.name;
      const state = document.createElement('small');
      state.textContent = status;
      row.append(label, state);
      rows.push(row);
    }
    list.replaceChildren(...rows);
    document.querySelector('#counts').textContent =
      files.length + ' found · ' + counts.saved + ' saved · ' + counts.failed + ' failed';
    const count = counts.ready + counts.failed;
    button.hidden = snapshot.running || !count;
    button.textContent = 'Download ' + count + (count === 1 ? ' file' : ' files');
  }
  let updating = false;
  async function update(toggle) {
    if (updating) return;
    updating = true;
    try {
      if (toggle && !running && !await checkHistory()) return;
      const code = toggle ? 'globalThis.archiveCollector?.toggle()' : 'globalThis.archiveCollector?.scan()';
      const [snapshot] = await browser.tabs.executeScript(tab.id, {code});
      render(snapshot);
    } catch {
      hint.textContent = 'Reopen the extension in the Discord tab to check progress.';
    } finally {
      updating = false;
    }
  }
  auto.onclick = () => update(true);
  button.onclick = async () => {
    if (updating) return;
    updating = true;
    try {
      if (await checkHistory()) background.enqueue(channel, files);
    } finally {
      updating = false;
    }
    update(false);
  };
  render(result);
  setInterval(() => update(false), 1250);
}

openArchive().catch(() => {
  hint.textContent = 'Could not read this tab. Reload Discord and reopen the extension.';
});
