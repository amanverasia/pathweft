// Headless Chrome checks: light/dark screenshots at 360 and 430 px, layout,
// promotion dialog, and the two-frame simulator end to end.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createRequire } from 'node:module';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const PAGES = path.resolve(HERE, '../src/main/assets/pages');
const SHOTS = path.join(os.homedir(), '.local/share/pathweft-build/checks/mini-demo/pages');
const EXTRA = path.join(os.homedir(), '.local/share/pathweft-build/checks/mini-demo/extra');
fs.mkdirSync(SHOTS, { recursive: true });
fs.mkdirSync(EXTRA, { recursive: true });
const require = createRequire(import.meta.url);
let failures = 0;
const check = (name, cond, detail = '') => {
  if (cond) console.log(`ok ${name}${detail ? ' ' + detail : ''}`);
  else { failures++; console.log(`FAIL ${name}${detail ? ' ' + detail : ''}`); }
};

function findPlaywright() {
  const cands = [];
  if (process.env.PLAYWRIGHT_CORE) cands.push(process.env.PLAYWRIGHT_CORE);
  const cache = path.join(os.homedir(), '.bun/install/cache/playwright-core');
  if (fs.existsSync(cache)) {
    for (const v of fs.readdirSync(cache)) {
      const p = path.join(cache, v, 'index.js');
      if (fs.existsSync(p)) cands.push(p);
    }
  }
  cands.push('playwright-core');
  for (const c of cands) { try { return require(c); } catch (e) {} }
  throw new Error('playwright-core not found');
}
function findChrome() {
  const base = path.join(os.homedir(), '.cache/ms-playwright');
  if (fs.existsSync(base)) {
    for (const d of fs.readdirSync(base)) {
      if (!d.startsWith('chromium_headless_shell')) continue;
      const p = path.join(base, d, 'chrome-headless-shell-linux64', 'chrome-headless-shell');
      if (fs.existsSync(p)) return p;
    }
  }
  if (process.env.CHROME && fs.existsSync(process.env.CHROME)) return process.env.CHROME;
  throw new Error('chrome-headless-shell not found');
}
const { chromium } = findPlaywright();
const browser = await chromium.launch({
  executablePath: findChrome(), headless: true,
  args: ['--no-sandbox', '--disable-dev-shm-usage', '--allow-file-access-from-files']
});

function engineOf(file, names) {
  const html = fs.readFileSync(path.join(PAGES, file), 'utf8');
  const m = html.match(/<script id="engine">([\s\S]*?)<\/script>/);
  return new Function(m[1] + ';return {' + names + '};')();
}
const C = engineOf('chess.html', 'startPos,legal,make,findMove,uci,checkVal');
const D = engineOf('dots.html', 'dotsRebuild,dotsStart,dotsApply,dotsCheck');
function dotsMoves(edges) {
  let st = D.dotsStart(); const out = [];
  edges.forEach((e, i) => {
    const who = st.turn === 0 ? 'a' : 'b';
    const nx = D.dotsApply(st, e, st.turn);
    if (!nx) throw new Error('bad test edge ' + e + ' at ' + i);
    out.push({ id: 'dm' + (i + 1), from: { id: who, alias: who === 'a' ? 'Asha' : 'Ben' }, data: { t: 'm', g: 1, n: i + 1, e, c: D.dotsCheck(nx) }, at: i + 1 });
    st = nx;
  });
  return out;
}
const DOTS_ENTRIES = dotsMoves([0, 4, 20, 21, 2]);
const DOTS_BONUS = dotsMoves([0, 4, 20, 1, 5, 22]);
const DOTS_FULL = dotsMoves(Array.from({ length: 40 }, (_, i) => i));
const BOARD_ENTRIES = [
  { id: 'n1', from: { id: 'a', alias: 'Asha' }, data: { t: 'q', k: 1, s: 'Where is the water point?' }, at: 1 },
  { id: 'n2', from: { id: 'b', alias: 'Ben' }, data: { t: 'q', k: 2, s: 'Sunset at 6?' }, at: 2 },
  { id: 'n3', from: { id: 'c', alias: 'Chitra' }, data: { t: 'q', k: 3, s: 'Who has the map?' }, at: 3 },
  { id: 'v1', from: { id: 'b', alias: 'Ben' }, data: { t: 'v', k: 4, r: 'n1', v: 1 }, at: 4 },
  { id: 'v2', from: { id: 'c', alias: 'Chitra' }, data: { t: 'v', k: 5, r: 'n1', v: 1 }, at: 5 },
  { id: 'v3', from: { id: 'a', alias: 'Asha' }, data: { t: 'v', k: 6, r: 'n1', v: 1 }, at: 6 },
  { id: 'v4', from: { id: 'a', alias: 'Asha' }, data: { t: 'v', k: 7, r: 'n2', v: 1 }, at: 7 },
  { id: 'an1', from: { id: 'a', alias: 'Asha' }, data: { t: 'a', k: 8, r: 'n2', v: 1 }, at: 8 }
];
const TREK_ENTRIES = [
  { id: 't1', from: { id: 'a', alias: 'Asha' }, data: { t: 'i', k: 1, n: 'Map' }, at: 1 },
  { id: 'c1', from: { id: 'a', alias: 'Asha' }, data: { t: 'c', k: 2, r: 'b:tent', v: 1 }, at: 2 },
  { id: 'c2', from: { id: 'b', alias: 'Ben' }, data: { t: 'c', k: 3, r: 'b:stove', v: 1 }, at: 3 },
  { id: 'p1', from: { id: 'c', alias: 'Chitra' }, data: { t: 'p', k: 4, r: 'b:rope', v: 1 }, at: 4 }
];
function chessEntries(moves, forWhite) {
  let pos = C.startPos(); const out = [];
  moves.forEach((s, i) => {
    const mv = C.findMove(pos, s), np = C.make(pos, mv);
    const whiteMove = i % 2 === 0;
    out.push({
      seq: i + 1, mine: whiteMove === forWhite, at: Date.now() - (moves.length - i) * 1000,
      data: { t: 'm', g: 1, n: i + 1, m: s, c: C.checkVal(np) }
    });
    pos = np;
  });
  return out;
}
function bridgeInit({ ctx, entries }) {
  let seq = entries.reduce((m, e) => Math.max(m, e.seq || 0), 0);
  const list = entries.map(e => JSON.parse(JSON.stringify(e)));
  window.__pwSent = [];
  window.__pwPosts = [];
  let postCb = null, stateCb = null;
  window.pathweft = {
    context: async () => JSON.parse(JSON.stringify(ctx)),
    post: async (obj) => {
      const from = ctx && ctx.me ? { id: ctx.me.id || 'a', alias: ctx.me.alias || 'You' } : { id: 'a', alias: 'You' };
      const e = { seq: ++seq, id: 'local-' + seq, mine: true, from, data: JSON.parse(JSON.stringify(obj)), at: Date.now() };
      list.push(e); window.__pwSent.push(obj); window.__pwPosts.push({ obj, t: performance.now() });
      return { seq: e.seq };
    },
    list: async () => JSON.parse(JSON.stringify(list)),
    onPost: (fn) => { postCb = fn; },
    onState: (fn) => { stateCb = fn; if (fn) fn({ waiting: 0, lastHeardMs: 0 }); },
    storage: { get: async () => null, set: async () => true }
  };
  window.__pwList = list;
  window.__pwPost = (e) => { if (postCb) postCb(e); };
  window.__pwPushState = (s) => { if (stateCb) stateCb(s); };
}
const MIDGAME = ['e2e4', 'e7e5', 'g1f3', 'b8c6', 'f1c4'];
const PROMO = ['a2a4', 'h7h5', 'a4a5', 'h5h4', 'a5a6', 'h4h3', 'a6b7', 'b8c6'];
const TICTAC_ENTRIES = [
  { id: 'e1', from: { id: 'a', alias: 'Asha' }, data: { k: 1, g: 1, i: 0, s: 1 }, at: 1 },
  { id: 'e2', from: { id: 'b', alias: 'Ben' }, data: { k: 2, g: 1, i: 4, s: 1 }, at: 2 },
  { id: 'e3', from: { id: 'a', alias: 'Asha' }, data: { k: 3, g: 1, i: 1, s: 2 }, at: 3 },
  { id: 'e4', from: { id: 'b', alias: 'Ben' }, data: { k: 4, g: 1, i: 8, s: 2 }, at: 4 }
];
const DRAW_ENTRIES = [
  { id: 'd1', from: { id: 'a', alias: 'Asha' }, data: { t: 'p', k: 1, d: [[17, 1], [18, 1], [19, 1], [33, 2], [34, 2], [35, 2], [49, 3], [50, 3], [51, 3]] }, at: 1 },
  { id: 'd2', from: { id: 'b', alias: 'Ben' }, data: { t: 'p', k: 2, d: [[85, 4], [86, 4], [101, 5], [117, 6]] }, at: 2 },
  { id: 'd3', from: { id: 'c', alias: 'Chitra' }, data: { t: 'p', k: 3, d: [[197, 7], [198, 7], [199, 7], [212, 7], [213, 7]] }, at: 3 }
];
const GROUP4 = (me = 'a', alias = 'Asha') => ({
  scope: 'group', me: { id: me, alias },
  peers: [{ id: 'b', alias: 'Ben' }, { id: 'c', alias: 'Chitra' }, { id: 'd', alias: 'Dev' }],
  page: { title: 'Group page', id: 'group' }, starter: me === 'a', name: 'Group page'
});
const QUIZ_ENTRIES = [
  { id: 'q1', from: { id: 'a', alias: 'Asha' }, data: { t: 'm', k: 1 }, at: 1 },
  { id: 'q2', from: { id: 'a', alias: 'Asha' }, data: { t: 'r', k: 2, n: 1, q: 'Which planet is the Red Planet?' }, at: 2 },
  { id: 'q3', from: { id: 'b', alias: 'Ben' }, data: { t: 'b', k: 3, n: 1, ms: 1340 }, at: 3 },
  { id: 'q4', from: { id: 'c', alias: 'Chitra' }, data: { t: 'b', k: 4, n: 1, ms: 2100 }, at: 4 }
];
const BILL_ENTRIES = [
  { id: 'j1', from: { id: 'a', alias: 'Asha' }, data: { t: 'j', k: 1 }, at: 1 },
  { id: 'j2', from: { id: 'b', alias: 'Ben' }, data: { t: 'j', k: 2 }, at: 2 },
  { id: 'j3', from: { id: 'c', alias: 'Chitra' }, data: { t: 'j', k: 3 }, at: 3 },
  { id: 'j4', from: { id: 'd', alias: 'Dev' }, data: { t: 'j', k: 4 }, at: 4 },
  { id: 'mum', from: { id: 'a', alias: 'Asha' }, data: { t: 'a', k: 5, n: 'Mum' }, at: 5 },
  { id: 'e1', from: { id: 'a', alias: 'Asha' }, data: { t: 'e', k: 6, p: 'a', a: 80000, n: 'Dinner' }, at: 6 },
  { id: 'e2', from: { id: 'b', alias: 'Ben' }, data: { t: 'e', k: 7, p: 'b', a: 40000, n: 'Taxi' }, at: 7 },
  { id: 'e3', from: { id: 'c', alias: 'Chitra' }, data: { t: 'e', k: 8, p: 'o:mum', a: 19950, n: 'Tea' }, at: 8 }
];
const POLL_ENTRIES = [
  { seq: 1, mine: false, at: 1, data: { t: 'q', r: 1, s: 'Where shall we eat tonight?\nPizza\nNoodles\nTacos' } },
  { seq: 2, mine: true, at: 2, data: { t: 'v', r: 1, i: 0 } },
  { seq: 3, mine: false, at: 3, data: { t: 'v', r: 1, i: 1 } }
];

async function openPage(name, { width = 360, height = 780, theme = 'light', ctx, entries = [], errors }) {
  const context = await browser.newContext({ viewport: { width, height }, colorScheme: theme, deviceScaleFactor: 1 });
  const page = await context.newPage();
  const errs = errors || [];
  page.on('console', m => { if (m.type() === 'error') errs.push(m.text()); });
  page.on('pageerror', e => errs.push(String(e)));
  await page.addInitScript(bridgeInit, { ctx, entries });
  await page.goto(pathToFileURL(path.join(PAGES, name)).href);
  await page.waitForTimeout(120);
  return { context, page, errs };
}
async function layoutInfo(page) {
  return page.evaluate(() => {
    const btns = [...document.querySelectorAll('button, textarea')].filter(e => {
      const r = e.getBoundingClientRect(); const cs = getComputedStyle(e);
      return r.width > 0 && r.height > 0 && cs.visibility !== 'hidden' && cs.display !== 'none';
    });
    const minBtn = btns.length ? Math.min(...btns.map(e => Math.min(e.getBoundingClientRect().width, e.getBoundingClientRect().height))) : 999;
    let overflow = [];
    for (const e of document.querySelectorAll('*')) {
      const r = e.getBoundingClientRect();
      if (r.right > window.innerWidth + 1 || r.left < -1) overflow.push(e.tagName + (e.id ? '#' + e.id : ''));
    }
    return {
      scrollW: document.documentElement.scrollWidth, innerW: window.innerWidth,
      scrollH: document.documentElement.scrollHeight, innerH: window.innerHeight,
      minBtn, overflow: overflow.slice(0, 5)
    };
  });
}

const cases = [
  {
    name: 'chess.html', shot: 'chess',
    white: { scope: 'contact', me: { alias: 'Asha' }, peer: { alias: 'Ben' }, page: { title: 'Chess', id: 'chess' }, starter: true },
    entries: (white) => chessEntries(MIDGAME, white)
  },
  {
    name: 'tictac.html', shot: 'tictac',
    white: { scope: 'contact', me: { id: 'a', alias: 'Asha' }, peer: { id: 'b', alias: 'Ben' }, page: { title: 'Tic-tac-toe', id: 'tictac' }, starter: true },
    entries: () => TICTAC_ENTRIES
  },
  {
    name: 'draw.html', shot: 'draw',
    white: GROUP4('a', 'Asha'),
    entries: () => DRAW_ENTRIES
  },
  {
    name: 'quiz.html', shot: 'quiz',
    white: GROUP4('a', 'Asha'),
    entries: () => QUIZ_ENTRIES
  },
  {
    name: 'bill.html', shot: 'bill',
    white: GROUP4('a', 'Asha'),
    entries: () => BILL_ENTRIES
  },
  {
    name: 'poll.html', shot: 'poll',
    white: null,
    ctx: { scope: 'contact', me: { alias: 'Ben' }, peer: { alias: 'Asha' }, page: { title: 'Poll', id: 'poll' }, starter: false },
    entries: () => POLL_ENTRIES
  },
  {
    name: 'hello.html', shot: 'hello',
    white: null,
    ctx: { scope: 'contact', me: { alias: 'Ben' }, peer: { alias: 'Asha' }, page: { title: 'Hello', id: 'hello' }, starter: false },
    entries: () => []
  },
  {
    name: 'board.html', shot: 'board', shotDir: EXTRA,
    white: GROUP4('a', 'Asha'),
    entries: () => BOARD_ENTRIES
  },
  {
    name: 'trek.html', shot: 'trek', shotDir: EXTRA,
    white: GROUP4('a', 'Asha'),
    entries: () => TREK_ENTRIES
  },
  {
    name: 'dots.html', shot: 'dots', shotDir: EXTRA,
    white: { scope: 'contact', me: { id: 'a', alias: 'Asha' }, peer: { id: 'b', alias: 'Ben' }, page: { title: 'Dots and Boxes', id: 'dots' }, starter: true },
    entries: () => DOTS_ENTRIES
  }
];
for (const c of cases) {
  for (const theme of ['light', 'dark']) {
    for (const width of [360, 430]) {
      const height = width === 360 ? 780 : 860;
      const ctx = c.white || c.ctx;
      const entries = c.entries(true);
      const { context, page, errs } = await openPage(c.name, { width, height, theme, ctx, entries });
      const info = await layoutInfo(page);
      const file = path.join(c.shotDir || SHOTS, `${c.shot}-${theme}-${width}.png`);
      await page.screenshot({ path: file });
      check(`shot ${path.basename(file)}`, errs.length === 0 && info.scrollW <= info.innerW && info.overflow.length === 0 && info.minBtn >= 40,
        `minBtn=${Math.round(info.minBtn)} scrollW=${info.scrollW}/${info.innerW} errs=${errs.length}${errs.length ? ' ' + errs[0].slice(0, 80) : ''}`);
      await context.close();
    }
  }
}

// Extra screenshots: poll form, chess as black, promotion dialog
{
  const ctx = { scope: 'contact', me: { alias: 'Asha' }, peer: { alias: 'Ben' }, page: { title: 'Poll', id: 'poll' }, starter: true };
  const { context, page, errs } = await openPage('poll.html', { width: 390, height: 860, theme: 'light', ctx, entries: [] });
  await page.screenshot({ path: path.join(SHOTS, 'poll-form-light-390.png') });
  check('shot poll-form-light-390.png', errs.length === 0);
  await context.close();
}
{
  const ctx = { scope: 'contact', me: { alias: 'Ben' }, peer: { alias: 'Asha' }, page: { title: 'Chess', id: 'chess' }, starter: false };
  const { context, page, errs } = await openPage('chess.html', { width: 390, height: 860, theme: 'light', ctx, entries: chessEntries(MIDGAME, false) });
  const firstSq = await page.locator('.q').first().getAttribute('data-sq');
  check('chess board turned for black', firstSq === 'h1' && errs.length === 0, `first=${firstSq}`);
  await page.screenshot({ path: path.join(SHOTS, 'chess-black-light-390.png') });
  await context.close();
}
{
  // Chess status: waiting while the own move is unacked, delivered once the state says waiting=0.
  const ctx = { scope: 'contact', me: { alias: 'Asha' }, peer: { alias: 'Ben' }, page: { title: 'Chess', id: 'chess' }, starter: true };
  const { context, page, errs } = await openPage('chess.html', { width: 390, height: 860, theme: 'light', ctx, entries: chessEntries(MIDGAME, true) });
  await page.evaluate(() => window.__pwPushState({ waiting: 1, lastHeardMs: 0 }));
  await page.waitForTimeout(30);
  const waitText = await page.locator('#m').textContent();
  await page.evaluate(() => window.__pwPushState({ waiting: 0, lastHeardMs: 0 }));
  await page.waitForTimeout(30);
  const deliveredText = await page.locator('#m').textContent();
  check('chess shows sent waiting then delivered from state', waitText === 'sent · waiting for the other phone' && deliveredText === 'delivered' && errs.length === 0, `${waitText} / ${deliveredText}`);
  await context.close();
}
{
  // Poll status: own vote delivery is known when the state says waiting=0.
  const ctx = { scope: 'contact', me: { alias: 'Ben' }, peer: { alias: 'Asha' }, page: { title: 'Poll', id: 'poll' }, starter: false };
  const entries = [
    { seq: 1, mine: false, at: 1, data: { t: 'q', r: 1, s: 'Where shall we eat?\nPizza\nTacos' } },
    { seq: 2, mine: true, at: 2, data: { t: 'v', r: 1, i: 0 } }
  ];
  const { context, page, errs } = await openPage('poll.html', { width: 390, height: 860, theme: 'light', ctx, entries });
  await page.evaluate(() => window.__pwPushState({ waiting: 1, lastHeardMs: 0 }));
  await page.waitForTimeout(30);
  const waitText = await page.locator('#s').textContent();
  await page.evaluate(() => window.__pwPushState({ waiting: 0, lastHeardMs: 0 }));
  await page.waitForTimeout(30);
  const deliveredText = await page.locator('#s').textContent();
  check('poll shows waiting then vote delivered from state', waitText === 'Waiting for the other phone…' && deliveredText.startsWith('Vote delivered.') && errs.length === 0, `${waitText} / ${deliveredText}`);
  await context.close();
}
{
  const ctx = { scope: 'contact', me: { alias: 'Asha' }, peer: { alias: 'Ben' }, page: { title: 'Chess', id: 'chess' }, starter: true };
  const { context, page, errs } = await openPage('chess.html', { width: 390, height: 860, theme: 'light', ctx, entries: chessEntries(PROMO, true) });
  await page.waitForFunction(() => document.querySelector('#t').textContent.includes('Your turn'));
  await page.locator('.q[data-sq="b7"]').click();
  const selOk = (await page.locator('.q[data-sq="b7"]').getAttribute('class')).includes('sel');
  const tgtOk = (await page.locator('.q[data-sq="b8"]').getAttribute('class')).includes('tgt');
  check('chess select shows target', selOk && tgtOk);
  await page.locator('.q[data-sq="b8"]').click();
  const promoShown = await page.locator('#p').isVisible();
  const promoBtns = await page.locator('#p button[data-p]').count();
  check('promotion dialog opens with 4 choices', promoShown && promoBtns === 4);
  await page.screenshot({ path: path.join(SHOTS, 'chess-promotion-light-390.png') });
  await page.locator('#p').click({ position: { x: 8, y: 8 } });
  const closedNoPost = !(await page.locator('#p').isVisible()) && (await page.evaluate(() => window.__pwSent.length)) === 0;
  check('promotion dialog cancel posts nothing', closedNoPost);
  await page.locator('.q[data-sq="b7"]').click();
  await page.locator('.q[data-sq="b8"]').click();
  await page.locator('#p button[data-p="q"]').click();
  await page.waitForTimeout(80);
  const sent = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  const b8 = page.locator('.q[data-sq="b8"]');
  const b8cls = await b8.getAttribute('class');
  const b8txt = await b8.textContent();
  check('promotion queen move posted', sent && sent.m === 'b7b8q' && sent.n === 9 && b8cls.includes('wp') && b8txt === '♛\uFE0E', JSON.stringify(sent));
  const pieceShots = await page.evaluate(() => {
    const q = document.querySelector('.q[data-sq="e1"]'), cs = getComputedStyle(q);
    return { txt: q.textContent, stroke: cs.webkitTextStrokeWidth || cs.getPropertyValue('-webkit-text-stroke-width'), shadow: cs.textShadow };
  });
  check('chess white pieces use fill+shadow no text-stroke', pieceShots.txt === '♚\uFE0E' && (pieceShots.stroke === '0px' || pieceShots.stroke === '') && pieceShots.shadow.includes('rgb(0, 0, 0)'), JSON.stringify(pieceShots));
  check('promotion page errors', errs.length === 0, errs.join(' | ').slice(0, 120));
  await context.close();
}

{
  const { context, page, errs } = await openPage('quiz.html', { width: 390, height: 860, theme: 'light', ctx: GROUP4('b', 'Ben'), entries: [QUIZ_ENTRIES[0], QUIZ_ENTRIES[1], QUIZ_ENTRIES[3]] });
  const buzzVisible = await page.locator('#buzz').isVisible();
  const qqText = await page.locator('#qq').textContent();
  const noteText = await page.locator('#note').textContent();
  check('quiz buzzer view shows BUZZ, question and per-phone note', buzzVisible && qqText.includes('Red Planet') && noteText.includes('measured on each phone') && errs.length === 0, `${buzzVisible} ${qqText}`);
  await page.screenshot({ path: path.join(SHOTS, 'quiz-buzz-light-390.png') });
  await context.close();
}

// Question board: cards, votes, adding, starter answered mark
{
  const { context, page, errs } = await openPage('board.html', { width: 360, height: 780, theme: 'light', ctx: GROUP4('a', 'Asha'), entries: BOARD_ENTRIES });
  const texts = await page.locator('.note .txt').allTextContents();
  const bys = await page.locator('.note .by').allTextContents();
  check('board shows notes sorted with authors and answered', texts.length === 3 && texts[0].includes('water point') && texts[1].includes('Sunset') && texts[2].includes('map') && bys[0].includes('Asha') && bys[1].includes('Ben') && bys[2].includes('Chitra') && (await page.locator('.ans').count()) === 1 && (await page.locator('.note .vote').count()) === 2);
  const n3 = page.locator('.note').filter({ hasText: 'map' });
  await n3.locator('.vote').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.note')].find(x => x.textContent.includes('map')); return n && n.querySelector('.vote') && n.querySelector('.vote').textContent.includes('Voted'); }, null, { timeout: 4000 });
  const up = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('board upvote shown and posted', up.t === 'v' && up.r === 'n3' && up.v === 1 && (await n3.locator('.vote').textContent()).includes('1') && Buffer.byteLength(JSON.stringify(up)) <= 380, JSON.stringify(up));
  await n3.locator('.vote').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.note')].find(x => x.textContent.includes('map')); return n && n.querySelector('.vote') && n.querySelector('.vote').textContent.includes('Upvote'); }, null, { timeout: 4000 });
  const back = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('board vote taken back', back.t === 'v' && back.r === 'n3' && back.v === 0 && (await n3.locator('.vote').textContent()).includes('0'), JSON.stringify(back));
  await page.locator('#q').fill('A brand new question?');
  await page.locator('#add').click();
  await page.waitForFunction(() => [...document.querySelectorAll('.note .txt')].some(e => e.textContent === 'A brand new question?'), null, { timeout: 4000 });
  const addPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  const nn = page.locator('.note').filter({ hasText: 'brand new' });
  check('board add note shows with author', addPost.t === 'q' && addPost.s === 'A brand new question?' && (await nn.locator('.by').textContent()).includes('Asha'));
  await page.locator('#q').fill('   ');
  await page.locator('#add').click();
  check('board empty note rejected', (await page.locator('#err').textContent()).includes('short'));
  await page.locator('#q').fill('x'.repeat(120));
  await page.locator('#add').click();
  await page.waitForFunction(() => [...document.querySelectorAll('.note .txt')].some(e => e.textContent.length === 120), null, { timeout: 4000 });
  const longPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('board 120-char note posted within 380 bytes', longPost.t === 'q' && longPost.s.length === 120 && Buffer.byteLength(JSON.stringify(longPost)) <= 380, `${Buffer.byteLength(JSON.stringify(longPost))}`);
  await nn.locator('.mark').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.note')].find(x => x.textContent.includes('brand new')); return n && n.textContent.includes('Answered'); }, null, { timeout: 4000 });
  const nnText = await nn.textContent();
  const ansCount = (nnText.match(/Answered/g) || []).length;
  check('board starter marks answered once with badge and Reopen', ansCount === 1 && (await nn.locator('.ans').count()) === 1 && (await nn.locator('.mark').textContent()) === 'Reopen' && errs.length === 0, `${ansCount} ${nnText.slice(0, 80)}`);
  await page.screenshot({ path: path.join(EXTRA, 'board-after-light-360.png') });
  await context.close();
}
{
  const { context, page, errs } = await openPage('board.html', { width: 390, height: 860, theme: 'dark', ctx: GROUP4('b', 'Ben'), entries: BOARD_ENTRIES });
  check('board non-starter has no answered button', (await page.locator('.mark').count()) === 0 && (await page.locator('#s').textContent()).includes('3 notes') && errs.length === 0);
  await context.close();
}

// Trek kit: built-ins, add, claim/give back, packed
{
  const { context, page, errs } = await openPage('trek.html', { width: 360, height: 780, theme: 'light', ctx: GROUP4('a', 'Asha'), entries: TREK_ENTRIES });
  const names = await page.locator('.item .nm').allTextContents();
  check('trek starts with six items plus added', names.length === 7 && names.slice(0, 6).join('|').toLowerCase() === 'tent|stove|water filter|first-aid kit|torch|rope' && names[6] === 'Map', names.join('|'));
  const water = page.locator('.item').filter({ hasText: 'Water filter' });
  await water.locator('.cl').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.item')].find(x => x.querySelector('.nm') && x.querySelector('.nm').textContent === 'Water filter'); return n && n.textContent.includes('Asha brings it'); }, null, { timeout: 4000 });
  const claimPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('trek I bring it shows name and posts', claimPost.t === 'c' && claimPost.r === 'b:water' && claimPost.v === 1 && (await water.locator('.cl').textContent()).includes('Give it back'), JSON.stringify(claimPost));
  await water.locator('.cl').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.item')].find(x => x.querySelector('.nm') && x.querySelector('.nm').textContent === 'Water filter'); return n && n.textContent.includes('No one yet'); }, null, { timeout: 4000 });
  const givePost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('trek tap again gives it back', givePost.t === 'c' && givePost.r === 'b:water' && givePost.v === 0 && (await water.locator('.cl').textContent()).includes('I bring it'), JSON.stringify(givePost));
  const stove = page.locator('.item').filter({ hasText: 'Stove' });
  check('trek other bringer shown without claim button', (await stove.locator('.br').textContent()).includes('Ben brings it') && (await stove.locator('.cl').count()) === 0);
  await water.locator('.pk').click();
  await page.waitForFunction(() => { const n = [...document.querySelectorAll('.item')].find(x => x.querySelector('.nm') && x.querySelector('.nm').textContent === 'Water filter'); return n && n.classList.contains('packed'); }, null, { timeout: 4000 });
  const packPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('trek tick packed', packPost.t === 'p' && packPost.r === 'b:water' && packPost.v === 1 && (await water.locator('.pk').getAttribute('aria-pressed')) === 'true');
  await page.locator('#n').fill('Headlamp');
  await page.locator('#add').click();
  await page.waitForFunction(() => [...document.querySelectorAll('.item .nm')].some(e => e.textContent === 'Headlamp'), null, { timeout: 4000 });
  const addPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('trek add item', addPost.t === 'i' && addPost.n === 'Headlamp' && (await page.locator('.item .nm').count()) === 8 && errs.length === 0, errs.join(' | ').slice(0, 100));
  await page.screenshot({ path: path.join(EXTRA, 'trek-after-light-360.png') });
  await context.close();
}

// Dots and Boxes: board, turn, bonus turn, illegal tap, new game
{
  const ctx = { scope: 'contact', me: { id: 'a', alias: 'Asha' }, peer: { id: 'b', alias: 'Ben' }, page: { title: 'Dots and Boxes', id: 'dots' }, starter: true };
  const { context, page, errs } = await openPage('dots.html', { width: 360, height: 780, theme: 'light', ctx, entries: DOTS_ENTRIES });
  check('dots board has 40 edges and 16 boxes', (await page.locator('#bd .hit').count()) === 40 && (await page.locator('#bd .bx').count()) === 16 && (await page.locator('#b0').textContent()) === '0' && (await page.locator('#b1').textContent()) === '1' && (await page.locator('#t').textContent()) === 'Your turn' && (await page.locator('#bd .bx').first().getAttribute('class')).includes('o1'));
  const styleBefore = await page.evaluate(() => {
    const lns = document.querySelectorAll('#bd .ln'), ng = document.querySelector('#ng'), cs = getComputedStyle(ng);
    return {
      empty: getComputedStyle(lns[3]).strokeWidth, drawn: getComputedStyle(lns[0]).strokeWidth,
      ngClass: ng.className, ngBg: cs.backgroundColor, ngBorder: cs.borderTopWidth
    };
  });
  check('dots undrawn lines thin, drawn thick, New game quiet outline while running', parseFloat(styleBefore.empty) <= 3 && parseFloat(styleBefore.drawn) >= 8 && !styleBefore.ngClass.includes('over') && styleBefore.ngBg === 'rgba(0, 0, 0, 0)' && parseFloat(styleBefore.ngBorder) >= 2, JSON.stringify(styleBefore));
  await page.locator('#bd .hit[data-e="3"]').click();
  const optClass = await page.locator('#bd .ln').nth(3).getAttribute('class');
  await page.waitForFunction(() => window.__pwSent.length >= 1, null, { timeout: 4000 });
  const movePost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('dots own tap shown at once and posted', optClass.includes('o0') && movePost.t === 'm' && movePost.g === 1 && movePost.n === 6 && movePost.e === 3 && typeof movePost.c === 'string' && Buffer.byteLength(JSON.stringify(movePost)) <= 380 && (await page.locator('#t').textContent()).includes("Ben's turn"), `${optClass} ${JSON.stringify(movePost)}`);
  await page.locator('#bd .hit[data-e="5"]').click();
  await page.waitForTimeout(200);
  const postsAfter = await page.evaluate(() => window.__pwSent.length);
  const e5Class = await page.locator('#bd .ln').nth(5).getAttribute('class');
  check('dots tap on the other turn does nothing', postsAfter === 1 && !e5Class.includes('o0') && !e5Class.includes('o1'), `${postsAfter} ${e5Class}`);
  check('dots page errors', errs.length === 0, errs.join(' | ').slice(0, 100));
  await page.screenshot({ path: path.join(EXTRA, 'dots-after-light-360.png') });
  await context.close();
}
{
  const ctx = { scope: 'contact', me: { id: 'a', alias: 'Asha' }, peer: { id: 'b', alias: 'Ben' }, page: { title: 'Dots and Boxes', id: 'dots' }, starter: true };
  const { context, page, errs } = await openPage('dots.html', { width: 360, height: 780, theme: 'light', ctx, entries: DOTS_BONUS });
  await page.locator('#bd .hit[data-e="21"]').click();
  await page.waitForFunction(() => window.__pwSent.length >= 1, null, { timeout: 4000 });
  const post = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  const boxes = await page.locator('#bd .bx').evaluateAll(es => es.slice(0, 2).map(e => e.getAttribute('class')));
  check('dots closing two boxes scores and keeps turn', post.e === 21 && (await page.locator('#b0').textContent()) === '2' && (await page.locator('#t').textContent()) === 'Your turn' && boxes.every(x => x.includes('o0')), `${JSON.stringify(post)} ${boxes}`);
  await page.locator('#bd .hit[data-e="3"]').click();
  await page.waitForFunction(() => window.__pwSent.length >= 2, null, { timeout: 4000 });
  const post2 = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('dots bonus turn allows another move', post2.n === 8 && post2.e === 3 && (await page.locator('#t').textContent()).includes("Ben's turn") && errs.length === 0);
  await context.close();
}
{
  const ctx = { scope: 'contact', me: { id: 'a', alias: 'Asha' }, peer: { id: 'b', alias: 'Ben' }, page: { title: 'Dots and Boxes', id: 'dots' }, starter: true };
  const { context, page, errs } = await openPage('dots.html', { width: 390, height: 860, theme: 'light', ctx, entries: DOTS_FULL });
  const full = D.dotsRebuild(DOTS_FULL, 'a', 'b');
  const want = full.winner === 0 ? 'You win!' : full.winner === 1 ? 'Ben wins' : 'Draw';
  const overStyle = await page.evaluate(() => { const ng = document.querySelector('#ng'), cs = getComputedStyle(ng); return { cls: ng.className, bg: cs.backgroundColor }; });
  check('dots finished game shows scores and winner with filled New game', full.over && (await page.locator('#t').textContent()) === want && (await page.locator('#b0').textContent()) === String(full.scores[0]) && (await page.locator('#b1').textContent()) === String(full.scores[1]) && overStyle.cls.includes('over') && overStyle.bg !== 'rgba(0, 0, 0, 0)', `${want} ${full.scores} ${JSON.stringify(overStyle)}`);
  await page.screenshot({ path: path.join(EXTRA, 'dots-over-light-390.png') });
  await page.locator('#ng').click();
  await page.waitForFunction(() => window.__pwSent.length >= 1, null, { timeout: 4000 });
  const ngPost = await page.evaluate(() => window.__pwSent[window.__pwSent.length - 1]);
  check('dots new game posts and resets to quiet button', ngPost.t === 'nw' && ngPost.g === 2 && (await page.locator('#t').textContent()) === 'Your turn' && (await page.locator('#b0').textContent()) === '0' && (await page.locator('#b1').textContent()) === '0' && !(await page.locator('#ng').getAttribute('class') || '').includes('over') && errs.length === 0, JSON.stringify(ngPost));
  await context.close();
}
{
  const ctx = { scope: 'contact', me: { id: 'b', alias: 'Ben' }, peer: { id: 'a', alias: 'Asha' }, page: { title: 'Dots and Boxes', id: 'dots' }, starter: false };
  const { context, page, errs } = await openPage('dots.html', { width: 360, height: 780, theme: 'light', ctx, entries: DOTS_ENTRIES });
  check('dots second phone sees same game', (await page.locator('#b0').textContent()) === '0' && (await page.locator('#b1').textContent()) === '1' && (await page.locator('#n1').textContent()).includes('Ben (you)') && (await page.locator('#t').textContent()).includes("Asha's turn") && errs.length === 0);
  await context.close();
}

// Simulator: two frames, real fake bridge, full games and pages
const simUrl = pathToFileURL(path.join(HERE, 'sim.html')).href;
const simCtx = await browser.newContext({ viewport: { width: 1120, height: 980 }, colorScheme: 'light', deviceScaleFactor: 1 });
const simPage = await simCtx.newPage();
const simErrs = [];
simPage.on('console', m => { if (m.type() === 'error') simErrs.push(m.text()); });
simPage.on('pageerror', e => simErrs.push(String(e)));
await simPage.goto(simUrl);
const fa = simPage.frameLocator('#fa'), fb = simPage.frameLocator('#fb');
async function waitHas(fl, sel, text, timeout = 10000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) {
    const t = await fl.locator(sel).textContent().catch(() => null);
    if (t && t.includes(text)) return true;
    await new Promise(r => setTimeout(r, 60));
  }
  return false;
}
async function waitUntil(fn, timeout = 8000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) {
    try { if (await fn()) return true; } catch (e) {}
    await new Promise(r => setTimeout(r, 80));
  }
  return false;
}
async function waitChess(fl) { await fl.locator('.q[data-sq="e2"]').waitFor({ timeout: 8000 }); }
async function setRange(id, val) {
  await simPage.evaluate(([i, v]) => {
    const el = document.getElementById(i); el.value = String(v);
    el.dispatchEvent(new Event('input', { bubbles: true }));
  }, [id, val]);
}
async function clickMove(fl, from, to) {
  await fl.locator(`.q[data-sq="${from}"]`).click();
  await fl.locator(`.q[data-sq="${to}"]`).click();
}
async function resetSim(delay = 0, loss = 0, order = 0, dbl = 0) {
  await setRange('delay', delay); await setRange('loss', loss);
  await setRange('order', order); await setRange('dbl', dbl);
  await simPage.locator('#reset').click();
  await waitChess(fa); await waitChess(fb);
  await new Promise(r => setTimeout(r, 150));
}
await waitChess(fa); await waitChess(fb);
check('sim loads both chess frames', simErrs.length === 0 && (await fa.locator('.q').count()) === 64 && (await fb.locator('.q').count()) === 64);

await resetSim();
check('sim chess start turn', await waitHas(fa, '#t', 'Your turn'));
check('sim black waits before first move', await waitHas(fb, '#m', 'Waiting for Asha'));
await clickMove(fa, 'f2', 'f3');
const moveStatus = await waitUntil(async () => {
  const t = await fa.locator('#m').textContent();
  return t === 'delivered' || t === 'sent · waiting for the other phone';
});
check('sim move status updates', moveStatus);
check('sim black sees its turn', await waitHas(fb, '#t', 'Your turn'));
check('sim white sees delivered after move arrives', await waitHas(fa, '#m', 'delivered'));
await clickMove(fb, 'e7', 'e5');
check('sim white turn after black', await waitHas(fa, '#t', 'Your turn'));
await clickMove(fa, 'g2', 'g4');
check('sim black turn again', await waitHas(fb, '#t', 'Your turn'));
await clickMove(fb, 'd8', 'h4');
const cmA = await waitHas(fa, '#t', 'Checkmate: Black');
const cmB = await waitHas(fb, '#t', 'Checkmate: Black');
check('sim checkmate shown on both phones', cmA && cmB, `A=${await fa.locator('#t').textContent()} B=${await fb.locator('#t').textContent()} m=${await fa.locator('#m').textContent()}/${await fb.locator('#m').textContent()}`);

await fa.locator('#ng').click();
check('sim new game resets both', (await waitHas(fa, '#t', 'Your turn')) && (await waitHas(fb, '#t', "Asha's turn")));
check('sim new game empty board', (await fb.locator('.q[data-sq="e2"]').textContent()) === '♟\uFE0E');
await fa.locator('#dr').click();
check('sim draw offer shows accept', await waitHas(fb, '#dr', 'Accept draw'));
await fb.locator('#dr').click();
check('sim draw agreed both', (await waitHas(fa, '#t', 'Draw agreed')) && (await waitHas(fb, '#t', 'Draw agreed')));
await fa.locator('#ng').click();
await waitHas(fa, '#t', 'Your turn');
await fa.locator('#rs').click();
const arm = (await fa.locator('#rs').textContent()) === 'Tap again';
await fa.locator('#rs').click();
check('sim resign both', arm && (await waitHas(fa, '#t', 'White resigned')) && (await waitHas(fb, '#t', 'White resigned')));
await simPage.screenshot({ path: path.join(SHOTS, 'sim-light.png') });

// lossy / reordered / doubled channel through the same simulator
await resetSim(40, 0, 60, 50);
await clickMove(fa, 'f2', 'f3');
await waitHas(fb, '#t', 'Your turn', 12000);
await clickMove(fb, 'e7', 'e5');
await waitHas(fa, '#t', 'Your turn', 12000);
await clickMove(fa, 'g2', 'g4');
await waitHas(fb, '#t', 'Your turn', 12000);
await clickMove(fb, 'd8', 'h4');
const lmA = await waitHas(fa, '#t', 'Checkmate: Black', 15000); const lmB = await waitHas(fb, '#t', 'Checkmate: Black', 15000);
check('sim lossy reordered doubled game ends same', lmA && lmB, `A=${await fa.locator('#t').textContent()} B=${await fb.locator('#t').textContent()} sentA=${await fa.locator('#m').textContent()} sentB=${await fb.locator('#m').textContent()}`);
const statsText = await simPage.locator('#stats').textContent();
check('sim stats update', /sent \d+ delivered/.test(statsText), statsText.slice(0, 80));

// bridge size limit error shown
const oversize = await simPage.evaluate(async () => {
  const f = document.getElementById('fa').contentWindow;
  try { await f.pathweft.post({ x: 'a'.repeat(400) }); return 'no-error'; }
  catch (e) { return String(e.message || e); }
});
check('sim bridge rejects over 380 bytes', oversize.includes('380'), oversize);

// Draw batching: own taps at once, at most one post per 1.5 s, packed under 380 bytes
{
  const { context, page, errs } = await openPage('draw.html', { width: 360, height: 780, theme: 'light', ctx: GROUP4('a', 'Asha'), entries: [] });
  const drag = async (cells2) => page.evaluate((list) => {
    const b = document.querySelector('#b'), r = b.getBoundingClientRect();
    const ev = (type, i) => b.dispatchEvent(new PointerEvent(type, {
      clientX: r.left + ((i % 16) + .5) * r.width / 16, clientY: r.top + (Math.floor(i / 16) + .5) * r.height / 16,
      bubbles: true, button: 0, pointerId: 1, isPrimary: true
    }));
    ev('pointerdown', list[0]);
    for (const i of list.slice(1)) ev('pointermove', i);
    ev('pointerup', list[list.length - 1]);
  }, cells2);
  const colors = () => page.evaluate(() => [...document.querySelectorAll('#b .q')].map(e => e.style.background));
  await drag([0, 1, 2, 3, 4]);
  let c0 = await colors();
  check('draw own taps shown at once', c0[0] !== 'rgb(255, 255, 255)' && c0[4] !== 'rgb(255, 255, 255)');
  await page.waitForTimeout(300);
  let posts = await page.evaluate(() => window.__pwPosts);
  check('draw batches taps into one post', posts.length === 1 && posts[0].obj.d.length === 5 && Buffer.byteLength(JSON.stringify(posts[0].obj)) <= 380, `posts=${posts.length} bytes=${posts.length ? Buffer.byteLength(JSON.stringify(posts[0].obj)) : 0}`);
  await drag([16, 17]);
  let c1 = await colors();
  const still = await page.evaluate(() => window.__pwPosts.length);
  check('draw own taps shown at once and waits 1.5 s before next post', c1[16] !== 'rgb(255, 255, 255)' && c1[17] !== 'rgb(255, 255, 255)' && still === 1, `posts=${still}`);
  await page.waitForTimeout(1400);
  posts = await page.evaluate(() => window.__pwPosts);
  check('draw second post after 1.5 s', posts.length === 2 && posts[1].t - posts[0].t >= 1450 && posts[1].obj.d.length === 2, `gap=${posts.length > 1 ? Math.round(posts[1].t - posts[0].t) : -1}`);
  await page.waitForTimeout(1600);
  // many taps: packed under 380 bytes, all eventually posted in order
  const many = Array.from({ length: 45 }, (_, i) => 32 + i);
  await drag(many);
  await page.waitForTimeout(1700);
  await page.waitForTimeout(1700);
  await page.waitForTimeout(1700);
  posts = await page.evaluate(() => window.__pwPosts);
  const sentCells = posts.slice(2).flatMap(p => p.obj.d.map(x => x[0]));
  const sizesOk = posts.every(p => Buffer.byteLength(JSON.stringify(p.obj)) <= 380);
  const gapsOk = posts.slice(1).every((p, i) => p.t - posts[i].t >= 1450);
  check('draw many taps packed <=380 bytes, spaced >=1.5 s, none lost', sizesOk && gapsOk && sentCells.length === 45 && new Set(sentCells).size === 45, `posts=${posts.length} cells=${sentCells.length} sizesOk=${sizesOk} gapsOk=${gapsOk}`);
  check('draw clear is an entry', await (async () => {
    await page.locator('#cl').click();
    await page.waitForTimeout(1700);
    const p = await page.evaluate(() => window.__pwPosts);
    return p[p.length - 1].obj.t === 'c' && (await colors()).every(x => x === 'rgb(255, 255, 255)');
  })());
  check('draw batching page errors', errs.length === 0, errs.join(' | ').slice(0, 120));
  await context.close();
}

// draw together through the 4-phone group simulator
await simPage.locator('#page').selectOption('draw');
for (const fid of ['#fa', '#fb', '#fc', '#fd']) await simPage.frameLocator(fid).locator('#b .q').first().waitFor({ timeout: 8000 });
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
for (const fid of ['#fa', '#fb', '#fc', '#fd']) await simPage.frameLocator(fid).locator('#b .q').first().waitFor({ timeout: 8000 });
const fdraw = ['#fa', '#fb', '#fc', '#fd'].map(id => simPage.frameLocator(id));
async function paintSim(frame, swIdx, cell) {
  await frame.locator('.sw').nth(swIdx).click();
  await frame.locator('#b').evaluate((b, i) => {
    const r = b.getBoundingClientRect();
    const opt = { clientX: r.left + ((i % 16) + .5) * r.width / 16, clientY: r.top + (Math.floor(i / 16) + .5) * r.height / 16, bubbles: true, button: 0, pointerId: 1 };
    b.dispatchEvent(new PointerEvent('pointerdown', opt));
    b.dispatchEvent(new PointerEvent('pointerup', opt));
  }, cell);
}
async function bgOf(frame, cell) { return frame.locator('#b .q').nth(cell).evaluate(e => e.style.background); }
async function waitBg(frame, cell, want, timeout = 6000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) { if (await bgOf(frame, cell) === want) return true; await new Promise(r => setTimeout(r, 60)); }
  return false;
}
await paintSim(fdraw[0], 2, 0); // A red at 0
const red = 'rgb(229, 57, 53)';
check('sim draw A paint reaches all four phones', (await Promise.all(fdraw.map(f => waitBg(f, 0, red)))).every(Boolean), `${await bgOf(fdraw[3], 0)}`);
await paintSim(fdraw[1], 4, 255); // B yellow at 255
const yellow = 'rgb(253, 216, 53)';
check('sim draw B paint reaches all four phones', (await Promise.all(fdraw.map(f => waitBg(f, 255, yellow)))).every(Boolean), `${await bgOf(fdraw[2], 255)}`);
// D goes away; A paints; D returns and catches up
await simPage.locator('#away').check();
await waitBg(fdraw[0], 0, red); // keep wait not needed
await simPage.waitForTimeout(1700);
await paintSim(fdraw[0], 5, 10); // A green at 10 while D away
const green = 'rgb(67, 160, 71)';
check('sim draw C gets paint while D away', await waitBg(fdraw[2], 10, green));
check('sim draw D is hidden while away', await simPage.locator('#fdaway').isVisible() && !(await simPage.locator('#fd').isVisible()));
const heldBefore = await simPage.locator('#stats').textContent();
await simPage.locator('#away').uncheck();
await fdraw[3].locator('#b .q').first().waitFor({ timeout: 8000 });
const dCaught = (await waitBg(fdraw[3], 0, red)) && (await waitBg(fdraw[3], 255, yellow)) && (await waitBg(fdraw[3], 10, green));
check('sim draw D returns and catches up', dCaught && /held \d+/.test(heldBefore), `heldBefore=${heldBefore.slice(0, 120)}`);
async function boardAll(frame) { return frame.locator('#b .q').evaluateAll(es => es.map(e => e.style.background).join(';')); }
await simPage.waitForTimeout(300);
const boards = await Promise.all(fdraw.map(boardAll));
check('sim draw all four phones same picture', boards.every(b => b === boards[0]));
await simPage.waitForTimeout(1700);
await fdraw[1].locator('#cl').click();
const white = 'rgb(255, 255, 255)';
const cleared = await Promise.all(fdraw.map(async f => { await f.locator('#b .q').nth(0).waitFor(); const t0 = Date.now(); while (Date.now() - t0 < 5000) { const b = await boardAll(f); if (b.split(';').every(x => x === white)) return true; await new Promise(r => setTimeout(r, 80)); } return false; }));
check('sim draw Clear empties all four phones', cleared.every(Boolean), JSON.stringify(cleared));
// lossy reordered doubled concurrent paints agree on every phone
await setRange('delay', 30); await setRange('loss', 0); await setRange('order', 100); await setRange('dbl', 50);
await simPage.locator('#reset').click();
for (const fid of ['#fa', '#fb', '#fc', '#fd']) await simPage.frameLocator(fid).locator('#b .q').first().waitFor({ timeout: 8000 });
await paintSim(fdraw[0], 6, 5);
await paintSim(fdraw[1], 2, 5);
await simPage.waitForTimeout(2500);
const boards2 = await Promise.all(fdraw.map(boardAll));
check('sim draw lossy reordered doubled phones agree', boards2.every(b => b === boards2[0]) && boards2[0].split(';')[5] !== white, `cell5=${boards2[0].split(';')[5]}`);

// tic-tac-toe through simulator
await simPage.locator('#page').selectOption('tictac');
await fa.locator('#b button').first().waitFor({ timeout: 8000 });
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await fa.locator('#b button').nth(0).click();
check('sim tictac A tap shows on both', (await waitHas(fb, '#t', 'Your turn')) && (await waitHas(fa, '#t', "Ben's turn")) && (await fb.locator('#b button').nth(0).textContent()) === 'X');
await fb.locator('#b button').nth(4).click();
check('sim tictac B turn to A', (await waitHas(fa, '#t', 'Your turn')) && (await waitHas(fb, '#t', "Asha's turn")));
await fa.locator('#b button').nth(1).click();
await waitHas(fb, '#t', 'Your turn');
await fb.locator('#b button').nth(8).click();
await waitHas(fa, '#t', 'Your turn');
await fa.locator('#b button').nth(2).click();
const winA = await waitHas(fa, '#t', 'You win!'), winB = await waitHas(fb, '#t', 'Asha wins');
check('sim tictac X wins on both', winA && winB && (await fa.locator('#b .win').count()) === 3, `A=${await fa.locator('#t').textContent()} B=${await fb.locator('#t').textContent()}`);
await fa.locator('#ag').click();
check('sim tictac again resets both', (await waitHas(fa, '#t', 'Your turn')) && (await waitHas(fb, '#t', "Asha's turn")) && (await fb.locator('#b button').nth(0).textContent()) === '');
// lossy/reordered tic-tac-toe converges
await setRange('delay', 40); await setRange('loss', 0); await setRange('order', 80); await setRange('dbl', 60);
await simPage.locator('#reset').click();
await fa.locator('#b button').first().waitFor({ timeout: 8000 });
await fa.locator('#b button').nth(0).click();
await waitHas(fb, '#t', 'Your turn', 12000);
await fb.locator('#b button').nth(4).click();
await waitHas(fa, '#t', 'Your turn', 12000);
await fa.locator('#b button').nth(1).click();
await waitHas(fb, '#t', 'Your turn', 12000);
await fb.locator('#b button').nth(8).click();
await waitHas(fa, '#t', 'Your turn', 12000);
await fa.locator('#b button').nth(2).click();
const lwA = await waitHas(fa, '#t', 'You win!', 15000), lwB = await waitHas(fb, '#t', 'Asha wins', 15000);
check('sim tictac lossy reordered doubled game agrees', lwA && lwB, `A=${await fa.locator('#t').textContent()} B=${await fb.locator('#t').textContent()}`);

// buzzer quiz through the 4-phone group simulator
await simPage.locator('#page').selectOption('quiz');
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
const fq = ['#fa', '#fb', '#fc', '#fd'].map(id => simPage.frameLocator(id));
for (const f of fq) await f.locator('#claim').waitFor({ timeout: 8000 });
await fq[0].locator('#claim').click();
await fq[0].locator('#form').waitFor({ timeout: 5000 });
check('sim quiz A claims master, B waits', await waitHas(fq[1], '#s', 'Waiting for Asha to start a round'));
await fq[0].locator('#qi').fill('Capital of France?');
await fq[0].locator('#go').click();
const qOnB = await waitHas(fq[1], '#qq', 'Capital of France?');
const buzzB = await fq[1].locator('#buzz').isVisible();
const noteB = await fq[1].locator('#note').textContent();
check('sim quiz round shows question, giant BUZZ and clock note', qOnB && buzzB && noteB.includes('measured on each phone'));
check('sim quiz master has no BUZZ button', !(await fq[0].locator('#buzz').isVisible()));
await fq[1].locator('#buzz').click();
await simPage.waitForTimeout(250);
await fq[2].locator('#buzz').click();
await simPage.waitForTimeout(250);
await fq[3].locator('#buzz').click();
async function rankTexts(frames) { return Promise.all(frames.map(async f => (await f.locator('#rank .r').allTextContents()).map(t => t.replace(' (you)', '')))); }
async function scoreTexts(frames) { return Promise.all(frames.map(f => f.locator('#sc .sc').allTextContents())); }
let ranks = null;
for (let i = 0; i < 60; i++) { ranks = await rankTexts(fq); if (ranks.every(r => r.length === 3)) break; await simPage.waitForTimeout(100); }
const scores1 = await scoreTexts(fq);
const rankSame1 = ranks.every(r => JSON.stringify(r) === JSON.stringify(ranks[0]));
const scoreSame1 = scores1.every(r => JSON.stringify(r) === JSON.stringify(scores1[0]));
check('sim quiz ranking fills on all four phones, smallest first', rankSame1 && ranks[0][0].includes('Ben') && ranks[0][1].includes('Chitra') && ranks[0][2].includes('Dev'), JSON.stringify(ranks[0]));
check('sim quiz scores after round 1 agree on all phones', scoreSame1 && JSON.stringify(scores1[0]).includes('Ben') && JSON.stringify(scores1[0]).includes('3'), JSON.stringify(scores1[0]));
check('sim quiz B cannot buzz twice', !(await fq[1].locator('#buzz').isVisible()) && (await fq[1].locator('#s').textContent()).includes('You buzzed'));
// round 2 with no question; D first
await fq[0].locator('#go').click();
const round2 = await waitHas(fq[3], '#qq', 'Round 2');
await fq[3].locator('#buzz').waitFor({ timeout: 4000 });
await fq[3].locator('#buzz').click();
await simPage.waitForTimeout(250);
await fq[2].locator('#buzz').click();
await simPage.waitForTimeout(250);
await fq[1].locator('#buzz').click();
let ranks2 = null;
for (let i = 0; i < 60; i++) { ranks2 = await rankTexts(fq); if (ranks2.every(r => r.length === 3 && r[0].includes('Dev'))) break; await simPage.waitForTimeout(100); }
const scores2 = await scoreTexts(fq);
check('sim quiz round 2 optional question and scores', round2 && ranks2.every(r => JSON.stringify(r) === JSON.stringify(ranks2[0])) && ranks2[0][0].includes('Dev') && scores2.every(r => JSON.stringify(r) === JSON.stringify(scores2[0])) && JSON.stringify(scores2[0]) !== JSON.stringify(scores1[0]), JSON.stringify(scores2[0]));
// D away during round 3, then returns and buzzes
await simPage.locator('#away').check();
await fq[0].locator('#go').click();
await waitHas(fq[1], '#qq', 'Round 3');
await fq[1].locator('#buzz').waitFor({ timeout: 4000 });
await fq[1].locator('#buzz').click();
await simPage.waitForTimeout(200);
await fq[2].locator('#buzz').click();
for (let i = 0; i < 40; i++) { const r = await rankTexts([fq[0]]); if (r[0].length === 2) break; await simPage.waitForTimeout(100); }
await simPage.waitForTimeout(300);
await simPage.locator('#away').uncheck();
await fq[3].locator('#qq').waitFor({ timeout: 8000 });
const dSeesRound = (await fq[3].locator('#qq').textContent()) === 'Round 3' && (await fq[3].locator('#note').textContent()).includes('measured on each phone');
await fq[3].locator('#buzz').waitFor({ timeout: 4000 });
await fq[3].locator('#buzz').click();
let ranks3 = null;
for (let i = 0; i < 60; i++) { ranks3 = await rankTexts(fq); if (ranks3.every(r => r.length === 3 && r.some(t => t.includes('Dev')))) break; await simPage.waitForTimeout(100); }
const scores3 = await scoreTexts(fq);
check('sim quiz D returns, buzzes and all four agree', dSeesRound && ranks3.every(r => JSON.stringify(r) === JSON.stringify(ranks3[0])) && scores3.every(r => JSON.stringify(r) === JSON.stringify(scores3[0])), JSON.stringify(ranks3[0]));

// split the bill through the 4-phone group simulator
await simPage.locator('#page').selectOption('bill');
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
const fbill = ['#fa', '#fb', '#fc', '#fd'].map(id => simPage.frameLocator(id));
for (const f of fbill) await f.locator('#add').waitFor({ timeout: 8000 });
async function waitTextsEqual(frames, sel, pred, timeout = 8000) {
  const t0 = Date.now();
  while (Date.now() - t0 < timeout) {
    const t = await Promise.all(frames.map(f => f.locator(sel).textContent().catch(() => null)));
    if (t.every(x => x != null && x === t[0] && pred(t[0]))) return t[0];
    await new Promise(r => setTimeout(r, 80));
  }
  return null;
}
let who = await waitTextsEqual(fbill, '#who', t => t.includes('4 share equally') && t.includes('Dev'));
check('sim bill all four join automatically', !!who, String(who));
await fbill[0].locator('#am').fill('800');
await fbill[0].locator('#wh').fill('Dinner');
await fbill[0].locator('#add').click();
let res = await waitTextsEqual(fbill, '#res', t => t.includes('pays') && t.includes('₹200'));
check('sim bill first expense splits on all four phones', !!res, String(res));
const delCounts = await Promise.all(fbill.map(f => f.locator('#bills .del').count()));
check('sim bill only own entry has Delete', delCounts.join(',') === '1,0,0,0', delCounts.join(','));
// add a person without a phone from B
await fbill[1].locator('#nn').fill('Mum');
await fbill[1].locator('#ap').click();
who = await waitTextsEqual(fbill, '#who', t => t.includes('Mum') && t.includes('5 share equally'));
check('sim bill phone-less person added from B reaches all phones', !!who, String(who));
// Mum pays 200
await fbill[1].locator('#pay').selectOption('o:mum');
await fbill[1].locator('#am').fill('600');
await fbill[1].locator('#wh').fill('Snacks');
await fbill[1].locator('#add').click();
res = await waitTextsEqual(fbill, '#res', t => t.includes('pays Mum') && t.includes('₹40'));
check('sim bill phone-less payer and equal shares agree', !!res, String(res));
// whole paise: 199.50
await fbill[0].locator('#am').fill('199.50');
await fbill[0].locator('#wh').fill('Tea');
await fbill[0].locator('#add').click();
const tot = await waitTextsEqual(fbill, '#tot', t => t.includes('₹1599.50') && t.includes('₹319.90'));
check('sim bill rupees parsed to whole paise', !!tot, String(tot));
// delete own entry on A (Dinner 800)
const rowsA = await fbill[0].locator('#bills .bill').allTextContents();
const dinnerRow = await fbill[0].locator('#bills .bill').filter({ hasText: 'Dinner' });
await dinnerRow.locator('.del').click();
const afterDel = await waitTextsEqual(fbill, '#tot', t => t.includes('₹799.50'));
const dinnerGone = await Promise.all(fbill.map(async f => !(await f.locator('#bills').textContent()).includes('Dinner')));
const billsLeft = await Promise.all(fbill.map(f => f.locator('#bills .bill').count()));
check('sim bill delete own entry removes it everywhere', !!afterDel && dinnerGone.every(Boolean) && rowsA.length === 3 && billsLeft.every(n => n === 2), String(afterDel));
const bDelete = await fbill[1].locator('#bills .del').count();
check('sim bill B still has Delete only on own bill', bDelete === 1);
// D away, reset, A adds a bill, D returns and catches up from scratch
await simPage.locator('#away').check();
await simPage.locator('#reset').click();
for (const f of [fbill[0], fbill[1], fbill[2]]) await f.locator('#add').waitFor({ timeout: 8000 });
await waitTextsEqual([fbill[0], fbill[1], fbill[2]], '#who', t => t.includes('3 share equally'));
await fbill[0].locator('#am').fill('300');
await fbill[0].locator('#wh').fill('Coffee');
await fbill[0].locator('#add').click();
await waitTextsEqual([fbill[0], fbill[1], fbill[2]], '#tot', t => t.includes('₹300'));
await simPage.waitForTimeout(300);
await simPage.locator('#away').uncheck();
await fbill[3].locator('#add').waitFor({ timeout: 8000 });
const all4 = await waitTextsEqual(fbill, '#res', t => t.includes('₹75') && t.includes('pays'));
const who4 = await waitTextsEqual(fbill, '#who', t => t.includes('4 share equally') && t.includes('Dev'));
const bills4 = await Promise.all(fbill.map(async f => (await f.locator('#bills .bill span').allTextContents()).join('|')));
check('sim bill D returns late and all four agree', !!all4 && !!who4 && bills4.every(b => b === bills4[0]) && bills4[0].includes('Coffee'), `${all4} | ${who4} | ${bills4[0]}`);

// poll through simulator
await simPage.locator('#page').selectOption('poll');
await fa.locator('#q').waitFor({ timeout: 8000 });
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await fa.locator('#q').fill('Tea or coffee?\nTea\nCoffee');
await fa.locator('#k').click();
const qShownB = await waitHas(fb, '#h', 'Tea or coffee?');
check('sim poll question arrives on B', qShownB);
await fb.locator('#r button').first().click();
check('sim poll B waiting after vote', await waitHas(fb, '#s', 'Waiting for the other phone…'));
await fa.locator('#r button').nth(1).click();
const both = (await waitHas(fa, '#s', 'Both answered.')) && (await waitHas(fb, '#s', 'Both answered.'));
const bars = await fb.locator('#r > div').count();
const barText = bars ? await fb.locator('#r > div').first().textContent() : '';
check('sim poll results bars on both', both && bars === 2 && barText.includes('50%'), barText);
await fa.locator('#g').click();
await fa.locator('#q').waitFor({ timeout: 4000 });
await fa.locator('#q').fill('Second question\nYes\nNo');
await fa.locator('#k').click();
check('sim poll ask again', (await waitHas(fa, '#h', 'Second question')) && (await waitHas(fb, '#h', 'Second question')));

// hello through simulator
await simPage.locator('#page').selectOption('hello');
await fa.locator('#name').waitFor({ timeout: 8000 });
const nameA = await fa.locator('#name').textContent();
const nameB = await fb.locator('#name').textContent();
check('sim hello shows sender name on both', nameA === 'Asha' && nameB === 'Asha', `${nameA}/${nameB}`);

// question board through the 4-phone group simulator
await simPage.locator('#page').selectOption('board');
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
const fboard = ['#fa', '#fb', '#fc', '#fd'].map(id => simPage.frameLocator(id));
await Promise.all(fboard.map(f => f.locator('#q').waitFor({ timeout: 8000 })));
check('sim board starts empty on all four', (await Promise.all(fboard.map(f => f.locator('.note').count()))).every(n => n === 0));
await fboard[0].locator('#q').fill('Where is the water point?');
await fboard[0].locator('#add').click();
const bt = await waitTextsEqual(fboard, '.note .txt', t => t.includes('water point'));
check('sim board A note reaches all four with author', !!bt);
await fboard[1].locator('.note .vote').click();
const vote1Ok = await waitUntil(async () => {
  const vals = await Promise.all(fboard.map(async (f, i) => i === 0
    ? (await f.locator('.note .vc').count()) === 1 && (await f.locator('.note .vc').textContent()).includes('1 vote')
    : (await f.locator('.note .vote').textContent()).includes('▲ 1')));
  return vals.every(Boolean);
});
check('sim board upvote reaches all four', vote1Ok);
check('sim board author has no vote button but sees count', (await fboard[0].locator('.note .vote').count()) === 0 && (await fboard[0].locator('.note .vc').textContent()).includes('1 vote'));
await fboard[1].locator('.note .vote').click();
await Promise.all(fboard.map(async (f, i) => i === 0
  ? f.locator('.note .vc').filter({ hasText: '0 votes' }).waitFor({ timeout: 8000 })
  : f.locator('.note .vote').filter({ hasText: '▲ 0' }).waitFor({ timeout: 8000 })));
check('sim board B vote back reaches all four', true);
await fboard[1].locator('#q').fill('Who has the map?');
await fboard[1].locator('#add').click();
await Promise.all(fboard.map(f => f.locator('.note').nth(1).waitFor({ timeout: 8000 })));
check('sim board second note reaches all four', (await Promise.all(fboard.map(f => f.locator('.note').count()))).every(n => n === 2) && (await fboard[0].locator('.note .txt').first().textContent()).includes('water point'));
await fboard[0].locator('.note').first().locator('.mark').click();
await Promise.all(fboard.map(f => f.locator('.ans').first().waitFor({ timeout: 8000 })));
check('sim board starter answered reaches all and member cannot mark', (await fboard[1].locator('.mark').count()) === 0 && (await fboard[1].locator('.ans').count()) === 1 && (await fboard[0].locator('.note').first().locator('.mark').textContent()) === 'Reopen' && ((await fboard[0].locator('.note').first().textContent()).match(/Answered/g) || []).length === 1);

// trek kit through the 4-phone group simulator
await simPage.locator('#page').selectOption('trek');
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
const ftrek = ['#fa', '#fb', '#fc', '#fd'].map(id => simPage.frameLocator(id));
await Promise.all(ftrek.map(f => f.locator('#n').waitFor({ timeout: 8000 })));
const trekNames = await Promise.all(ftrek.map(f => f.locator('.item .nm').allTextContents()));
check('sim trek six items on all four', trekNames.every(n => n.length === 6 && n.join('|').toLowerCase() === 'tent|stove|water filter|first-aid kit|torch|rope'));
await ftrek[0].locator('.item').filter({ hasText: 'Tent' }).locator('.cl').click();
await Promise.all(ftrek.map(f => f.locator('.item').filter({ hasText: 'Tent' }).locator('.br').filter({ hasText: 'Asha brings it' }).waitFor({ timeout: 8000 })));
check('sim trek claim reaches all with name', (await ftrek[1].locator('.item').filter({ hasText: 'Tent' }).locator('.cl').count()) === 0);
await ftrek[0].locator('.item').filter({ hasText: 'Tent' }).locator('.cl').click();
await Promise.all(ftrek.map(f => f.locator('.item').filter({ hasText: 'Tent' }).locator('.br').filter({ hasText: 'No one yet' }).waitFor({ timeout: 8000 })));
check('sim trek give back reaches all', true);
await setRange('delay', 800);
await Promise.all([
  ftrek[0].locator('.item').filter({ hasText: 'Torch' }).locator('.cl').click(),
  ftrek[1].locator('.item').filter({ hasText: 'Torch' }).locator('.cl').click()
]);
const t0 = Date.now(); let bring = null;
while (Date.now() - t0 < 9000) {
  const a = await ftrek[0].locator('.item').filter({ hasText: 'Torch' }).locator('.br').textContent().catch(() => '');
  const b = await ftrek[1].locator('.item').filter({ hasText: 'Torch' }).locator('.br').textContent().catch(() => '');
  if (!a.includes('No one yet') && !b.includes('No one yet') && a === b) { bring = a; break; }
  await new Promise(r => setTimeout(r, 100));
}
check('sim trek simultaneous claims agree on both', !!bring && (bring.includes('Asha brings it') || bring.includes('Ben brings it')), String(bring));
await setRange('delay', 0);
await ftrek[2].locator('.item').filter({ hasText: 'Water filter' }).locator('.pk').click();
await Promise.all(ftrek.map(f => f.locator('.item').filter({ hasText: 'Water filter' }).locator('.pk.on').waitFor({ timeout: 8000 })));
check('sim trek packed reaches all', true);
await ftrek[3].locator('#n').fill('Map');
await ftrek[3].locator('#add').click();
await Promise.all(ftrek.map(f => f.locator('.item').filter({ hasText: 'Map' }).waitFor({ timeout: 8000 })));
check('sim trek added item reaches all four', (await Promise.all(ftrek.map(f => f.locator('.item').count()))).every(n => n === 7));

// dots and boxes through the two-phone contact simulator
await simPage.locator('#page').selectOption('dots');
await setRange('delay', 0); await setRange('loss', 0); await setRange('order', 0); await setRange('dbl', 0);
await simPage.locator('#reset').click();
const fdots = [fa, fb];
await Promise.all(fdots.map(f => f.locator('#bd .hit').first().waitFor({ timeout: 8000 })));
check('sim dots both phones start ready', (await fa.locator('#t').textContent()) === 'Your turn' && (await fb.locator('#t').textContent()) === "Asha's turn" && (await fa.locator('#bd .hit').count()) === 40);
await fa.locator('#bd .hit[data-e="0"]').click();
check('sim dots A move shows on both', await waitHas(fa, '#t', "Ben's turn") && await waitHas(fb, '#t', 'Your turn') && (await fb.locator('#bd .ln').nth(0).getAttribute('class')).includes('o0'));
await fb.locator('#bd .hit[data-e="4"]').click();
check('sim dots B move returns turn to A', await waitHas(fa, '#t', 'Your turn') && await waitHas(fb, '#t', "Asha's turn") && (await fa.locator('#bd .ln').nth(4).getAttribute('class')).includes('o1'));
await fa.locator('#bd .hit[data-e="20"]').click();
await waitHas(fb, '#t', 'Your turn');
await fb.locator('#bd .hit[data-e="21"]').click();
const bStill = await waitHas(fb, '#t', 'Your turn');
const scoresAgree = await waitHas(fa, '#b1', '1') && await waitHas(fb, '#b1', '1');
check('sim dots closing box scores and keeps turn', bStill && scoresAgree && (await fa.locator('#t').textContent()).includes("Ben's turn") && (await fa.locator('#bd .ln').nth(21).getAttribute('class')).includes('o1'), `A=${await fa.locator('#t').textContent()} B=${await fb.locator('#t').textContent()}`);
await fb.locator('#bd .hit[data-e="2"]').click();
check('sim dots bonus move then turn to A', await waitHas(fa, '#t', 'Your turn') && await waitHas(fb, '#t', "Asha's turn"));
await fa.locator('#ng').click();
const ngReset = await waitUntil(async () => {
  const ta = await fa.locator('#t').textContent().catch(() => '');
  const tb = await fb.locator('#t').textContent().catch(() => '');
  const sA = await fa.locator('#b1').textContent().catch(() => 'x');
  const sB = await fb.locator('#b1').textContent().catch(() => 'x');
  const cA = await fa.locator('#bd .ln').nth(0).getAttribute('class').catch(() => '');
  const cB = await fb.locator('#bd .ln').nth(0).getAttribute('class').catch(() => '');
  return ta === 'Your turn' && tb === "Asha's turn" && sA === '0' && sB === '0' && !cA.includes('o0') && !cB.includes('o0');
});
check('sim dots new game resets both', ngReset);
await setRange('delay', 30); await setRange('loss', 0); await setRange('order', 90); await setRange('dbl', 60);
await simPage.locator('#reset').click();
await Promise.all(fdots.map(f => f.locator('#bd .hit').first().waitFor({ timeout: 8000 })));
await fa.locator('#bd .hit[data-e="0"]').click();
const rd1 = await waitHas(fb, '#t', 'Your turn', 12000);
await fb.locator('#bd .hit[data-e="4"]').click();
const rd2 = await waitHas(fa, '#t', 'Your turn', 12000);
check('sim dots delayed reordered doubled exchange agrees', rd1 && rd2 && (await fa.locator('#bd .ln').nth(4).getAttribute('class')).includes('o1') && (await fb.locator('#bd .ln').nth(0).getAttribute('class')).includes('o0'));
check('sim no page errors', simErrs.length === 0, simErrs.join(' | ').slice(0, 160));

await simCtx.close();
await browser.close();
console.log(failures ? `FAILURES ${failures}` : 'ALL BROWSER CHECKS PASS');
process.exit(failures ? 1 : 0);
