(() => {
  const channel = location.pathname.match(/^\/channels\/(?:@me|\d+)\/(\d+)(?:\/\d+)?\/?$/)?.[1];
  if (!channel || !/^https:\/\/(?:(?:ptb|canary)\.)?discord\.com$/.test(location.origin)) return null;

  const previous = globalThis.archiveCollector;
  if (previous?.channel === channel) return previous.scan();
  previous?.scan();

  const files = new Map();
  const excluded = /\.(?:jpe?g|jfif|jpe|pjpeg|png|apng|gifv?|webp|avif|bmp|dib|svgz?|ico|cur|tiff?|heic|heif|jxl|jp2|psd|tga|dds|exr|hdr|dng|raw|cr2|nef|arw|qoi|ppm|pgm|pbm|icns|mov|mp4|webm)$/i;

  function collect(link) {
    try {
      const url = new URL(link.href);
      if (!['https://cdn.discordapp.com', 'https://media.discordapp.net'].includes(url.origin)
          || url.username || url.password) return;
      const match = url.pathname.match(/^\/attachments\/(\d+)\/(\d+)\/([^/]+)$/);
      if (!match || match[1] !== channel) return;
      const name = decodeURIComponent(match[3]).replace(/[.\s]+$/, '');
      if (!name || excluded.test(name)) return;
      const id = match[2];
      if (url.hostname === 'media.discordapp.net' && files.get(id)?.original) return;
      files.set(id, {id, name, url: url.href, original: url.hostname === 'cdn.discordapp.com'});
    } catch {
      // A malformed link must not prevent collection of other files.
    }
  }

  let running = false;
  let note = 'Start at the newest message to cover the whole channel. Images, MOV, MP4 and WebM are skipped.';
  let timer, lastPosition, idle, sent, generation = 0;

  function stop(reason, cancel = true) {
    running = false;
    generation++;
    clearTimeout(timer);
    note = reason;
    if (cancel) browser.runtime.sendMessage({type: 'archive', channel, stop: true}).catch(() => {});
  }

  function scrollArea() {
    const list = document.querySelector('main [data-list-id="chat-messages"], [role="main"] [data-list-id="chat-messages"], main ol[id^="chat-messages"], [role="main"] [id^="chat-messages-"]');
    for (let node = list; node && node !== document.body; node = node.parentElement) {
      if (node.clientHeight && /^(auto|scroll)$/.test(getComputedStyle(node).overflowY)) return node;
    }
  }

  async function step(run) {
    if (generation !== run || !scan()) return;
    const area = scrollArea();
    if (!area) {
      stop('Cannot locate the message list. Wait for Discord to load and try again.', false);
      return;
    }
    const batch = [];
    for (const file of files.values()) {
      if (!sent.has(file.id)) batch.push(file);
      if (batch.length === 8) break;
    }
    if (batch.length) {
      const accepted = await browser.runtime.sendMessage({type: 'archive', channel, files: batch});
      if (generation !== run) return;
      if (accepted) batch.forEach(file => sent.add(file.id));
      idle = 0;
      note = 'Queuing downloads…';
    } else {
      const first = area.querySelector('[id^="chat-messages-"]')?.id;
      const position = [first, area.scrollTop, area.scrollHeight].join('/');
      idle = position === lastPosition ? idle + 1 : 0;
      lastPosition = position;
      if (idle >= 16) {
        stop('No older messages loaded for 12 seconds. Restart if Discord was slow.', false);
        return;
      }
      note = idle ? 'Waiting for older messages…' : 'Scrolling through older messages…';
      area.scrollTop -= Math.max(1, Math.floor(area.clientHeight * 0.7));
    }
    timer = setTimeout(() => tick(run), 750);
  }

  function tick(run) {
    step(run).catch(() => {
      if (generation === run) stop('Archive paused after an error. Reopen the extension to retry.', false);
    });
  }

  function toggle() {
    if (running) {
      stop('Stopped. Downloads already started will finish.');
    } else {
      running = true;
      idle = 0;
      lastPosition = null;
      sent = new Set();
      note = 'Starting…';
      tick(++generation);
    }
    return scan();
  }

  function scan() {
    if (location.pathname.split('/')[3] !== channel) {
      if (running) stop('Channel changed.');
      observer.disconnect();
      delete globalThis.archiveCollector;
      return null;
    }
    document.querySelectorAll('main a[href*="/attachments/"], [role="main"] a[href*="/attachments/"]').forEach(collect);
    return {channel, running, note, files: [...files.values()]};
  }

  let pending = false;
  const observer = new MutationObserver(() => {
    if (pending) return;
    pending = true;
    requestAnimationFrame(() => {
      pending = false;
      if (globalThis.archiveCollector?.observer === observer) scan();
    });
  });
  observer.observe(document.body, {subtree: true, childList: true, attributes: true, attributeFilter: ['href']});
  globalThis.archiveCollector = {channel, observer, scan, toggle};
  return scan();
})();
