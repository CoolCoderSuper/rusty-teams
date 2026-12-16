// node --test scripts/teamsjs-host.test.mjs
// Run the actual host script with in-memory WebView2 frame and broker doubles.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { runInNewContext } from 'node:vm';

const origin = 'https://app.example';
const template = readFileSync(new URL('../crates/app-base/src/task_dialog/host_page.html', import.meta.url), 'utf8');

function host() {
  const frame = () => ({
    contentWindow: {
      messages: [],
      postMessage(message, target) {
        assert.equal(target, origin);
        this.messages.push(structuredClone(message));
      },
    },
    setAttribute() {}, getAttribute() { return 'allow-scripts'; }, remove() {},
  });
  const app = frame();
  const modal = {
    style: {}, querySelector() { return {}; },
    append(child) { this.child = child; },
    showModal() { this.open = true; }, close() { this.open = false; },
  };
  const clock = { now: () => clock.ms, ms: 0 };
  const webview = { addEventListener(_, fn) { this.receive = fn; } };
  const window = { chrome: {webview}, addEventListener(_, fn) { this.receive = fn; } };
  const document = { createElement: frame, getElementById: id => id === 'app' ? app : modal };
  const claims = Buffer.from(JSON.stringify({aud: 'client', tid: 'tenant', oid: 'user'})).toString('base64url');
  let requests = 0;
  const acquire = async () => ({idToken: 'mock.' + claims + '.mock', token: String(++requests), expiresIn: 3600});
  runInNewContext(template.split('<script>')[1].split('</script>')[0]
    .replace('__CONFIG__', JSON.stringify({url: origin, marginMs: 60000}))
    .replace('__ACQUIRE__', '(async () => acquire)'),
    {window, document, URL, TextDecoder, Date: clock, atob, acquire});
  return {
    clock, modal, app: app.contentWindow,
    send: data => webview.receive({data}),
    from: (source, func, ...args) => window.receive({origin, source, data: {func, args}}),
  };
}

test('URL dialogs relay both ways, return only to their caller and discard stale replies', () => {
  const {app, modal, send, from} = host();
  const open = {kind: 'openDialog', call: {id: 42}, url: origin + '/task', appId: 'app'};
  send(open);
  assert.equal(modal.open, true);
  const child = modal.child.contentWindow;
  from(app, 'messageForChild', 'ready');
  assert.deepEqual(child.messages.pop(), {func: 'messageForChild', args: ['ready']});
  from(child, 'messageForParent', 'done');
  assert.deepEqual(app.messages.pop(), {func: 'messageForParent', args: ['done']});
  from(child, 'tasks.completeTask', {answer: 1}, ['app']);
  assert.equal(modal.open, false);
  assert.deepEqual(app.messages.pop(), {id: 42, args: ['', {answer: 1}]});
  send(open);
  from(child, 'tasks.completeTask', 'stale');
  send({kind: 'post', dialogId: 1, message: 'stale'});
  assert.equal(modal.child.contentWindow.messages.length, 0);
  assert.equal(modal.open, true);
  modal.oncancel({preventDefault() {}});
  assert.deepEqual(app.messages.pop(), {id: 42, args: ['Cancelled', '']});
});

test('cached nested auth returns remaining seconds and honors force refresh', async () => {
  const {app, clock, send} = host();
  async function token(forceRefresh = false) {
    send({kind: 'authToken', origin, nestedApp: {clientId: 'client'},
      bridge: {tenant: 'tenant', user: 'user', forceRefresh}});
    await new Promise(resolve => setImmediate(resolve));
    return JSON.parse(app.messages.pop().args[1]).token;
  }
  assert.equal((await token()).expires_in, 3600);
  clock.ms += 50 * 60000;
  const cached = await token();
  assert.equal(cached.expires_in, 600);
  assert.equal(cached.access_token, '1');
  assert.equal((await token(true)).access_token, '2');
  clock.ms += 59 * 60000;
  assert.equal((await token()).access_token, '3');
});
