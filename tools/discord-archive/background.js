// The queue survives closing the popup. Keep only download IDs after submission.
const jobs = new Map();
const queue = [];
let busy = false;

function filename(channel, file) {
  const safe = file.name.normalize('NFC')
    .replace(/[<>:"/\\|?*\x00-\x1f\x7f\u202a-\u202e\u2066-\u2069]/g, '_');
  return 'Discord/' + channel + '/' + file.id + '-' + [...safe].slice(-55).join('');
}

async function drain() {
  if (busy) return;
  busy = true;
  while (queue.length) {
    const {channel, file} = queue.shift();
    try {
      const download = await browser.downloads.download({
        url: file.url, filename: filename(channel, file),
        conflictAction: 'uniquify', saveAs: false
      });
      jobs.set(file.id, download);
      // Recheck newly submitted files too, even within the same session.
      if (!trackedByChannel.has(channel)) trackedByChannel.set(channel, new Set());
      trackedByChannel.get(channel).add(file.id);
      // A small transfer may finish before the download promise resolves.
      const [item] = await browser.downloads.search({id: download});
      if (item && item.state !== 'in_progress') {
        jobs.set(file.id, item.state === 'complete' ? 'saved' : 'failed');
      }
    } catch {
      jobs.set(file.id, 'failed');
    }
    await new Promise(resolve => setTimeout(resolve, 500));
  }
  busy = false;
}

function enqueue(channel, files, owner) {
  for (const file of files) {
    if (jobs.has(file.id) && jobs.get(file.id) !== 'failed') continue;
    jobs.set(file.id, 'queued');
    queue.push({owner, channel, file: {...file}});
  }
  drain();
}

browser.downloads.onChanged.addListener(change => {
  if (!change.state || change.state.current === 'in_progress') return;
  for (const [id, download] of jobs) {
    if (download === change.id) jobs.set(id, change.state.current === 'complete' ? 'saved' : 'failed');
  }
});

function archiveStatus(id) {
  const job = jobs.get(id);
  return typeof job === 'number' ? 'downloading' : job || 'ready';
}

browser.runtime.onMessage.addListener((message, sender) => {
  if (!sender.tab || message.type !== 'archive') return;
  const owner = sender.tab.id + '/' + message.channel;
  if (message.stop) {
    for (let i = queue.length - 1; i >= 0; i--) {
      if (queue[i].owner !== owner) continue;
      jobs.delete(queue[i].file.id);
      queue.splice(i, 1);
    }
    return Promise.resolve(true);
  }
  if (queue.length >= 8) return Promise.resolve(false);
  enqueue(message.channel, message.files, owner);
  return Promise.resolve(true);
});

// Rebuild the channel index on resume, including downloads from earlier runs.
// Signed URLs can change. The channel and attachment IDs in our paths do not.
const trackedByChannel = new Map();

async function refreshArchive(channel) {
  if (!/^\d+$/.test(channel)) throw new Error('Invalid channel');
  const items = await browser.downloads.search({query: [channel]});
  const found = new Map();
  for (const item of items) {
    const match = item.filename.replaceAll('\\', '/').match(/(?:^|\/)Discord\/(\d+)\/(\d+)-/);
    if (!match || match[1] !== channel) continue;
    const id = match[2];
    if (item.state === 'complete' && item.exists) found.set(id, 'saved');
    if (item.state === 'in_progress' && !found.has(id)) found.set(id, item.id);
  }
  for (const id of trackedByChannel.get(channel) || []) {
    if (!found.has(id) && jobs.get(id) === 'saved') jobs.delete(id);
  }
  for (const [id, state] of found) {
    if (jobs.get(id) !== 'queued' && typeof jobs.get(id) !== 'number') jobs.set(id, state);
  }
  trackedByChannel.set(channel, new Set(found.keys()));
}
