import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';

const script = name => readFileSync(new URL(name, import.meta.url), 'utf8');

test('collects original files across scrolls and isolates channels', () => {
  const base = 'https://cdn.discordapp.com/attachments/12/';
  const signed = base + '30/model%20one.zip?ex=123&hm=abc';
  let links = [signed, signed.replace('cdn.discordapp.com', 'media.discordapp.net'),
    base + '31/x.JpG?size=2', base + '32/x%2Ewebp', base + '33/x.svg',
    base + '35/movie.MoV?ex=123', base + '36/video%2Emp4', base + '37/a.WEBM',
    base + '34/%FF', signed.replace('/12/', '/13/'),
    signed.replace('discordapp.com', 'discordapp.com.example.org').replace('30/', '35/')];
  const page = vm.createContext({
    URL, location: new URL('https://discord.com/channels/1/12'),
    document: {querySelectorAll: () => links.map(href => ({href}))},
    MutationObserver: class { observe() {} disconnect() {} }
  });
  const run = () => vm.runInContext(script('collect.js'), page);
  const result = run();
  assert.equal(result.files.length, 1);
  assert.equal(result.files[0].url, signed);
  assert.equal(result.files[0].name, 'model one.zip');
  links = [base + '36/new.whacker'];
  assert.equal(run().files.length, 2);
  page.location.pathname = '/channels/1/13';
  assert.equal(run().files.length, 0);
});

test('queues once, sanitizes paths and retries failures', async () => {
  const calls = [];
  const context = vm.createContext({
    setTimeout: callback => callback(),
    browser: {runtime: {onMessage: {addListener() {}}}, downloads: {
      onChanged: {addListener() {}},
      async download(options) { calls.push(options); return calls.length; },
      async search({id}) { return [{state: id === 1 ? 'interrupted' : 'complete'}]; }
    }}
  });
  vm.runInContext(script('background.js'), context);
  const file = {id: '30', name: '../evil.zip', url: 'https://example.org'};
  context.enqueue('12', [file, file]);
  await new Promise(setImmediate);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].filename, 'Discord/12/30-.._evil.zip');
  assert.equal(context.archiveStatus('30'), 'failed');
  context.enqueue('12', [file]);
  await new Promise(setImmediate);
  assert.equal(context.archiveStatus('30'), 'saved');
  context.enqueue('12', [file]);
  assert.equal(calls.length, 2);
});

test('auto mode scrolls, downloads new links, waits at the top and stops safely', async () => {
  let next, top = 100;
  const area = {
    clientHeight: 100, scrollHeight: 200, querySelector: () => null,
    get scrollTop() { return top; },
    set scrollTop(value) { top = Math.max(0, value); }
  };
  const messages = [];
  const page = vm.createContext({
    URL, location: new URL('https://discord.com/channels/1/12'),
    document: {
      querySelector: () => area,
      querySelectorAll: () => (top ? ['1/a.zip'] : ['2/b.zip','3/c.png'])
        .map(path => ({href: 'https://cdn.discordapp.com/attachments/12/' + path}))
    },
    getComputedStyle: () => ({overflowY: 'auto'}),
    MutationObserver: class { observe() {} disconnect() {} },
    setTimeout(fn) { next = fn; }, clearTimeout() { next = null; },
    browser: {runtime: {async sendMessage(msg) { messages.push(msg); return true; }}}
  });
  vm.runInContext(script('collect.js'), page);
  const collector = page.archiveCollector;
  collector.toggle();
  for (let i = 0; i < 30; i++) {
    await new Promise(setImmediate);
    if (!next) break;
    const fn = next;
    next = null;
    fn();
  }
  assert.equal(top, 0);
  assert.deepEqual(messages.flatMap(msg => msg.files.map(file => file.id)), ['1','2']);
  assert.equal(collector.scan().running, false);
  collector.toggle();
  collector.toggle();
  assert.equal(messages.at(-1).stop, true);
  collector.toggle();
  page.location.pathname = '/channels/1/13';
  assert.equal(collector.scan(), null);
  assert.equal(messages.at(-1).stop, true);
});

test('resume skips existing and active downloads but retries missing or interrupted files', async () => {
  const calls = [];
  const history = [
    {filename: '/Downloads/Discord/12/30-a.whacker', state: 'complete', exists: true},
    {filename: '/Downloads/Discord/12/31-a.whacker', state: 'complete', exists: false},
    {filename: '/Downloads/Discord/12/32-a.whacker', state: 'interrupted', exists: true},
    {filename: '/Downloads/Discord/123/33-a.whacker', state: 'complete', exists: true},
    {filename: 'C:\\Discord\\12\\34-a.whacker', state: 'in_progress', id: 99}
  ];
  const context = vm.createContext({
    setTimeout: callback => callback(),
    browser: {runtime: {onMessage: {addListener() {}}}, downloads: {
      onChanged: {addListener() {}},
      async search({id}) { return id ? [{state: 'complete'}] : history; },
      async download(options) { calls.push(options.filename); return calls.length; }
    }}
  });
  vm.runInContext(script('background.js'), context);
  await context.refreshArchive('12');
  context.enqueue('12', ['30','31','32','33','34'].map(id => ({id, name: 'a.whacker'})));
  await new Promise(setImmediate);
  assert.deepEqual(calls, ['31','32','33'].map(id => 'Discord/12/' + id + '-a.whacker'));
  assert.equal(context.archiveStatus('30'), 'saved');
  assert.equal(context.archiveStatus('34'), 'downloading');
  history[0].exists = false;
  await context.refreshArchive('12');
  assert.equal(context.archiveStatus('30'), 'ready');
});
