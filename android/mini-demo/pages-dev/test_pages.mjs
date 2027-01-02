// Node tests for the mini-pages: sizes, chess rules (perft + positions),
// untrusted input, and 200 random full games through a lossy fake bridge.
import fs from 'node:fs';
import path from 'node:path';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const OUT = path.resolve(HERE, '../src/main/assets/pages');
const LIMITS = { 'chess.html': 6144, 'poll.html': 2048, 'hello.html': 2048, 'tictac.html': 2048, 'draw.html': 3072, 'quiz.html': 3072, 'bill.html': 4096, 'board.html': 6144, 'trek.html': 6144, 'dots.html': 6144 };
let failures = 0;
function check(name, cond, detail = '') {
  if (cond) console.log(`ok ${name}${detail ? ' ' + detail : ''}`);
  else { failures++; console.log(`FAIL ${name}${detail ? ' ' + detail : ''}`); }
}
function engineOf(file, names = 'startPos,legal,make,findMove,uci,checkVal,rebuild,att,col,other,sqName') {
  const html = fs.readFileSync(path.join(OUT, file), 'utf8');
  const m = html.match(/<script id="engine">([\s\S]*?)<\/script>/);
  if (!m) throw new Error('no engine in ' + file);
  return new Function(m[1] + ';return {' + names + '};')();
}
function gz(buf) { return zlib.gzipSync(buf, { level: 9 }).length; }

// 1. Sizes and static page constraints
for (const [name, limit] of Object.entries(LIMITS)) {
  const buf = fs.readFileSync(path.join(OUT, name));
  const size = gz(buf);
  const text = buf.toString('utf8');
  const required = [
    text.includes('<title>'), text.includes('name="description"'),
    text.includes("default-src 'none'"), text.includes("style-src 'unsafe-inline'"),
    text.includes("script-src 'unsafe-inline'"), text.includes('img-src data:'),
    !/<script[^>]+src=|<link\b|https?:\/\//i.test(text),
    !/eval\s*\(|innerHTML|new Function|fetch\s*\(|XMLHttpRequest/.test(text),
  ];
  check('size ' + name, size <= limit && required.every(Boolean), `${size}/${limit} gz, raw=${buf.length}`);
}

const C = engineOf('chess.html');
const P = engineOf('poll.html', 'pollRebuild');

// 2. Perft counts on the start position and known test positions
function fen(f) {
  const a = f.trim().split(/\s+/), b = new Array(64).fill('');
  let i = 0;
  for (const ch of a[0]) {
    if (ch === '/') continue;
    if (ch >= '1' && ch <= '8') i += +ch; else b[i++] = ch;
  }
  let c = 0; const s = a[2] || '';
  if (s.includes('K')) c |= 1; if (s.includes('Q')) c |= 2;
  if (s.includes('k')) c |= 4; if (s.includes('q')) c |= 8;
  return { b, t: a[1] === 'b' ? 'b' : 'w', c, ep: a[3] && a[3] !== '-' ? (8 - (+a[3][1])) * 8 + 'abcdefgh'.indexOf(a[3][0]) : -1 };
}
function perft(p, d) {
  if (!d) return 1;
  const ms = C.legal(p);
  if (d === 1) return ms.length;
  let n = 0;
  for (const m of ms) n += perft(C.make(p, m), d - 1);
  return n;
}
const perftCases = [
  ['start', null, [20, 400, 8902, 197281]],
  ['kiwipete castling', 'r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1', [48, 2039, 97862]],
  ['en passant', '8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1', [14, 191, 2812, 43238]],
  ['promotion castling', 'r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1', [6, 264, 9467]],
  ['promotion check', 'rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8', [44, 1486, 62379]],
];
for (const [name, f, exp] of perftCases) {
  const p = f ? fen(f) : C.startPos();
  const got = exp.map((_, i) => perft(p, i + 1));
  check('perft ' + name, JSON.stringify(got) === JSON.stringify(exp), JSON.stringify(got));
}

// 3. Targeted rule tests
{
  const k = fen('r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1');
  const us = C.legal(k).map(C.uci);
  check('castling both sides', us.includes('e1g1') && us.includes('e1c1'));
  const ck = C.make(k, C.findMove(k, 'e1g1'));
  check('castling moves rook', ck.b[62] === 'K' && ck.b[61] === 'R' && ck.b[63] === '' && (ck.c & 3) === 0);
  const through = fen('4kr2/8/8/8/8/8/8/4K2R w K - 0 1');
  check('castling through check refused', !C.legal(through).some(m => C.uci(m) === 'e1g1'));
  const inCheck = fen('4r1k1/8/8/8/8/8/8/4K2R w K - 0 1');
  check('castling in check refused', !C.legal(inCheck).some(m => C.uci(m) === 'e1g1'));
  const noRook = fen('r3k2r/8/8/8/8/8/8/4K3 w kq - 0 1');
  check('castling without rook refused', !C.legal(noRook).some(m => ['e1g1', 'e1c1'].includes(C.uci(m))));
}
{
  const ep = fen('4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 1');
  const m = C.findMove(ep, 'e5d6');
  const np = C.make(ep, m);
  check('en passant removes pawn', !!m && np.b[19] === 'P' && np.b[27] === '' && np.b[28] === '' && np.ep === -1);
  const noEp = fen('4k3/8/8/3pP3/8/8/8/4K3 w - - 0 1');
  check('en passant only when offered', !C.findMove(noEp, 'e5d6'));
  const dbl = fen('4k3/8/8/8/8/8/4P3/4K3 w - - 0 1');
  const after = C.make(dbl, C.findMove(dbl, 'e2e4'));
  check('double push sets ep', after.ep === 44 && C.make(after, C.findMove(after, 'e8d8')).ep === -1);
}
{
  const pr = fen('4k3/P7/8/8/8/8/8/4K3 w - - 0 1');
  const us = C.legal(pr).filter(m => m.f === 8 && m.t === 0).map(C.uci).sort();
  check('promotion four choices', JSON.stringify(us) === JSON.stringify(['a7a8b', 'a7a8n', 'a7a8q', 'a7a8r']));
  const pieces = ['q', 'r', 'b', 'n'].map(x => C.make(pr, C.findMove(pr, 'a7a8' + x)).b[0]);
  check('promotion places piece', pieces.join('') === 'QRBN');
  const bp = fen('4k3/8/8/8/8/8/p7/4K3 b - - 0 1');
  const bus = C.legal(bp).filter(m => m.f === 48 && m.t === 56).map(C.uci).sort();
  check('black promotion four choices', JSON.stringify(bus) === JSON.stringify(['a2a1b', 'a2a1n', 'a2a1q', 'a2a1r']));
}
{
  const stale = fen('7k/5Q2/6K1/8/8/8/8/8 b - - 0 1');
  check('stalemate no moves not in check', C.legal(stale).length === 0 && !C.att(stale, stale.b.indexOf('k'), 'w'));
  const mate = fen('7k/6Q1/6K1/8/8/8/8/8 b - - 0 1');
  const k = mate.b.indexOf('k');
  check('checkmate no moves in check', C.legal(mate).length === 0 && C.att(mate, k, 'w'));
  const chk = fen('4k3/8/8/8/8/8/4R3/4K3 b - - 0 1');
  check('check detected', C.att(chk, chk.b.indexOf('k'), 'w') && C.legal(chk).length > 0);
  const st = C.startPos();
  const after = C.make(st, C.findMove(st, 'e2e4'));
  check('check value changes', C.checkVal(st) !== C.checkVal(after) && C.checkVal(after) === C.checkVal(C.make(C.startPos(), C.findMove(C.startPos(), 'e2e4'))));
}

// 4. Rebuild from lists: legality, checksums, doubles, old moves, bad input
function moveEntry(seq, mine, g, n, pos, moveStr) {
  const mv = C.findMove(pos, moveStr);
  if (!mv) throw new Error('bad test move ' + moveStr);
  const np = C.make(pos, mv);
  return { seq, mine, data: { t: 'm', g, n, m: moveStr, c: C.checkVal(np) }, at: seq };
}
function views(log) {
  // log: [seq, color:'w'|'b', data]
  const v = { w: [], b: [] };
  for (const [seq, col, data] of log) {
    v[col].push({ seq, mine: true, data, at: seq });
    v[col === 'w' ? 'b' : 'w'].push({ seq, mine: false, data, at: seq });
  }
  return v;
}
function sameState(a, b) {
  return a.g === b.g && C.checkVal(a.pos) === C.checkVal(b.pos) && a.over === b.over &&
    a.reason === b.reason && a.winner === b.winner && a.moves.length === b.moves.length;
}
{
  let pos = C.startPos(), seq = 0;
  const log = [];
  const seqMoves = ['e2e4', 'e7e5', 'g1f3', 'b8c6', 'f1c4'];
  for (let i = 0; i < seqMoves.length; i++) {
    seq++;
    const mv = C.findMove(pos, seqMoves[i]);
    const np = C.make(pos, mv);
    log.push([seq, i % 2 === 0 ? 'w' : 'b', { t: 'm', g: 1, n: i + 1, m: seqMoves[i], c: C.checkVal(np) }]);
    pos = np;
  }
  const v = views(log);
  // JSON string data variant
  const vString = { w: v.w.map(e => ({ ...e, data: JSON.stringify(e.data) })), b: v.b.map(e => ({ ...e, data: JSON.stringify(e.data) })) };
  const sw = C.rebuild(v.w, 'w'), sb = C.rebuild(v.b, 'b');
  const sws = C.rebuild(vString.w, 'w');
  check('rebuild both sides agree', sameState(sw, sb) && C.checkVal(sw.pos) === C.checkVal(pos) && sw.moves.length === 5);
  check('rebuild accepts JSON string data', C.checkVal(sws.pos) === C.checkVal(pos) && sws.moves.length === 5);
  // doubled seq and doubled content
  const dup = [...v.w, { ...v.w[0] }, { ...v.w[0], seq: 999 }];
  const sdup = C.rebuild(dup, 'w');
  check('rebuild ignores doubles', sdup.moves.length === 5 && sameState(sdup, sw));
  // out of order entries (reverse) still rebuilds
  const srev = C.rebuild(v.w.slice().reverse(), 'w');
  check('rebuild ignores order', sameState(srev, sw));
  // wrong checksum / illegal move ignored
  const badCheck = [...v.w, { seq: 101, mine: true, data: { t: 'm', g: 1, n: 6, m: 'd2d4', c: 'wrong' } }];
  check('rebuild ignores bad checksum', sameState(C.rebuild(badCheck, 'w'), sw));
  const illegal = [...v.w, { seq: 102, mine: true, data: { t: 'm', g: 1, n: 6, m: 'e1e8', c: 'x' } }];
  check('rebuild ignores illegal move', sameState(C.rebuild(illegal, 'w'), sw));
  // wrong side / missing move blocks later moves
  const gap = [v.w[1], v.w[2], v.w[3], v.w[4]];
  const sgap = C.rebuild(gap, 'w');
  check('rebuild waits for missing move', sgap.moves.length === 0 && C.checkVal(sgap.pos) === C.checkVal(C.startPos()));
  // new game resets and old moves ignored
  const ng = [...v.w, { seq: 200, mine: true, data: { t: 'nw', g: 2 } }];
  const sng = C.rebuild(ng, 'w');
  const ng2 = [...ng, { seq: 201, mine: true, data: { t: 'm', g: 2, n: 1, m: 'd2d4', c: C.checkVal(C.make(C.startPos(), C.findMove(C.startPos(), 'd2d4'))) } }];
  const sng2 = C.rebuild(ng2, 'w');
  check('new game resets and old moves ignored', sng.g === 2 && sng.moves.length === 0 && sng2.moves.length === 1 && sng2.moves[0].f === C.findMove(C.startPos(), 'd2d4').f);
  // resign from both views
  const rsW = C.rebuild([...v.w, { seq: 300, mine: true, data: { t: 'rs', g: 1 } }], 'w');
  const rsB = C.rebuild([...v.b, { seq: 300, mine: false, data: { t: 'rs', g: 1 } }], 'b');
  check('resign result agrees', rsW.over && rsB.over && rsW.reason === 'resign' && rsW.winner === 'b' && rsB.winner === 'b');
  // draw offer then accept
  const doW = C.rebuild([...v.w, { seq: 301, mine: true, data: { t: 'do', g: 1, n: 5 } }], 'w');
  const doB = C.rebuild([...v.b, { seq: 301, mine: false, data: { t: 'do', g: 1, n: 5 } }], 'b');
  const daW = C.rebuild([...v.w, { seq: 301, mine: true, data: { t: 'do', g: 1, n: 5 } }, { seq: 302, mine: false, data: { t: 'da', g: 1, n: 5 } }], 'w');
  const daB = C.rebuild([...v.b, { seq: 301, mine: false, data: { t: 'do', g: 1, n: 5 } }, { seq: 302, mine: true, data: { t: 'da', g: 1, n: 5 } }], 'b');
  check('draw offer pending then agreed', !doW.over && doW.pending === 'w' && doB.pending === 'w' && daW.over && daB.over && daW.reason === 'draw' && daB.reason === 'draw');
  // checkmate through rebuild (fool's mate)
  let cp = C.startPos(), cs = 0; const clog = [];
  for (const [i, m] of ['f2f3', 'e7e5', 'g2g4', 'd8h4'].entries()) {
    cs++;
    const mv = C.findMove(cp, m), np = C.make(cp, mv);
    clog.push([cs, i % 2 === 0 ? 'w' : 'b', { t: 'm', g: 1, n: i + 1, m, c: C.checkVal(np) }]);
    cp = np;
  }
  const cv = views(clog);
  const cw = C.rebuild(cv.w, 'w'), cb = C.rebuild(cv.b, 'b');
  check('checkmate result agrees', cw.over && cb.over && cw.reason === 'checkmate' && cw.winner === 'b' && cb.reason === 'checkmate' && cw.check && cb.check);
  // stalemate through rebuild? construct known sequence? use direct rebuild with FEN impossible; covered by rule test.
  // bad input fuzz
  let threw = false;
  const junk = [null, 1, 'x', [], {}, '{"t":"m"}', { seq: 1, mine: true, data: null }, { seq: 2, mine: false, data: { t: 'm', g: 1, n: -1, m: 'e2e4', c: 'x' } },
    { seq: 3, mine: true, data: { t: 'm', g: 1, n: 1, m: 'zzzz', c: 'x' } }, { seq: 4, mine: true, data: { t: 'nw', g: 1e9 } },
    { seq: 5, mine: true, data: { t: 'do', g: 1, o: -5 } }, { seq: 6, mine: false, data: 'not json' }];
  try {
    for (let i = 0; i < 500; i++) {
      const fuzz = [{ seq: i + 100, mine: i % 2 === 0, data: { t: 'm', g: 1, n: 1 + (i % 9), m: 'a1a1', c: 'x'.repeat(i % 10) } }];
      const s = C.rebuild(junk.concat(fuzz), i % 2 ? 'w' : 'b');
      if (!Number.isInteger(s.g) || s.pos.b.length !== 64 || !Array.isArray(s.legal)) threw = true;
    }
  } catch (e) { threw = true; }
  check('bad input handled safely', !threw);
  // poll rebuild validation and votes
  const q = { t: 'q', r: 1, s: 'Tea or coffee?\nTea\nCoffee' };
  const pe = (seq, mine, data) => ({ seq, mine, data, at: seq });
  const p0 = P.pollRebuild([pe(1, true, q), pe(2, true, { t: 'v', r: 1, i: 1 }), pe(3, false, { t: 'v', r: 1, i: 1 })]);
  check('poll rebuild counts votes', p0.r === 1 && p0.q === 'Tea or coffee?' && p0.mine === 1 && p0.peer === 1 && p0.a.length === 2);
  const pBad = P.pollRebuild([pe(1, true, q), pe(2, true, { t: 'v', r: 1, i: 9 }), pe(3, false, { t: 'v', r: 1, i: -1 }), pe(4, false, null), pe(5, false, 'x'), pe(6, false, { t: 'q', r: 1, s: 'x' })]);
  check('poll rejects bad votes and questions', pBad.r === 1 && pBad.mine === -1 && pBad.peer === -1);
  let pThrow = false;
  try { for (let i = 0; i < 300; i++) P.pollRebuild([null, 1, 'x', { seq: i, mine: i % 2, data: { t: 'q', r: i, s: 5 } }, { seq: i + 999, mine: true, data: { t: 'v', r: 1, i: 'x' } }]); } catch (e) { pThrow = true; }
  check('poll bad input safe', !pThrow);
}

// 4b. Tic-tac-toe engine: deterministic set rebuild, order, doubles, late phone, bad input
const TT = engineOf('tictac.html', 'ttRebuild');
const ttSig = s => [s.g, s.b.map(x => x || '.').join(''), s.win ? s.win.p + s.win.l.join('') : '', s.over ? 1 : 0, s.next].join('|');
const ttE = (who, k, g, i, s) => ({ id: who + k + '-' + g + '-' + (i ?? 'a'), from: { id: who, alias: who === 'a' ? 'Asha' : 'Ben' }, data: { k, g, i, s }, at: k * 7 });
const ttA = (who, k, g) => ({ id: who + 'a' + k + '-' + g, from: { id: who, alias: who === 'a' ? 'Asha' : 'Ben' }, data: { k, g }, at: k * 7 });
{
  const game = [ttE('a', 1, 1, 0, 1), ttE('b', 2, 1, 1, 1), ttE('a', 3, 1, 4, 2), ttE('b', 4, 1, 2, 2), ttE('a', 5, 1, 8, 3)];
  const sa = TT.ttRebuild(game, 'a', true, 'b'), sb = TT.ttRebuild(game, 'b', false, 'a');
  check('tictac X wins diagonal both phones', ttSig(sa) === ttSig(sb) && sa.mk === 5 && sa.win && sa.win.p === 'X' && sa.win.l.join('') === '048' && sa.over, ttSig(sa));
  const rev = TT.ttRebuild(game.slice().reverse(), 'a', true, 'b');
  check('tictac order independent', ttSig(rev) === ttSig(sa));
  const dbl = TT.ttRebuild([...game, ...game, game[3]], 'b', false, 'a');
  check('tictac doubles ignored', ttSig(dbl) === ttSig(sb));
  const late = TT.ttRebuild([], 'b', false, 'a');
  const caught = TT.ttRebuild(game, 'b', false, 'a');
  check('tictac late phone catches up', late.b.join('') === '' && ttSig(caught) === ttSig(sa));
  const extra = [...game, ttE('a', 6, 1, 3, 3), ttE('b', 7, 1, 5, 3)];
  check('tictac moves after win ignored', ttSig(TT.ttRebuild(extra, 'a', true, 'b')) === ttSig(sa));
  const next = [...game, ttA('b', 6, 2), ttE('a', 7, 2, 4, 1), ttE('b', 8, 2, 0, 1)];
  const sn = TT.ttRebuild(next, 'a', true, 'b'), snb = TT.ttRebuild(next, 'b', false, 'a');
  check('tictac again starts game 2 on both', sn.g === 2 && snb.g === 2 && sn.b.map(x=>x||'.').join('') === 'O...X....' && !sn.over && sn.next === 'X' && ttSig(sn) === ttSig(snb), ttSig(sn));
  const bothAgain = TT.ttRebuild([...next, ttA('a', 9, 2)], 'b', false, 'a');
  check('tictac both again stays game 2', bothAgain.g === 2 && bothAgain.b.map(x=>x||'.').join('') === 'O...X....');
  const old = TT.ttRebuild([...next, ttE('a', 10, 1, 7, 3)], 'b', false, 'a');
  check('tictac late old-game move ignored', ttSig(old) === ttSig(snb));
  // draw game full board
  const draw = [ttE('a', 1, 1, 0, 1), ttE('b', 2, 1, 1, 1), ttE('a', 3, 1, 2, 2), ttE('b', 4, 1, 4, 2), ttE('a', 5, 1, 3, 3), ttE('b', 6, 1, 5, 3), ttE('a', 7, 1, 7, 4), ttE('b', 8, 1, 6, 4), ttE('a', 9, 1, 8, 5)];
  const sd = TT.ttRebuild(draw, 'a', true, 'b');
  check('tictac draw full board', sd.over && !sd.win && sd.b.join('') === 'XOXXOOOXX', ttSig(sd));
  // same move number twice from same player: lowest (k, from.id, id) wins deterministically
  const tie = [...game.slice(0, 2), ttE('a', 9, 1, 6, 2), ttE('a', 3, 1, 4, 2), ttE('b', 4, 1, 2, 2)];
  check('tictac concurrent same counter deterministic', ttSig(TT.ttRebuild(tie, 'a', true, 'b')) === ttSig(TT.ttRebuild(tie.slice().reverse(), 'b', false, 'a')) && TT.ttRebuild(tie, 'a', true, 'b').b[4] === 'X');
  // wrong-turn / bad input
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"k":1,"g":1,"i":0,"s":1}' },
    { id: 'foreign', from: { id: 'eve', alias: 'Eve' }, data: { k: 0.5, g: 1, i: 0, s: 1 } },
    { id: 'j2', from: { id: 'a' }, data: { k: 1, g: 1, i: 9, s: 1 } }, { id: 'j3', from: { id: 'a' }, data: { k: 1, g: 1, i: 0, s: 0 } },
    { id: 'j4', from: {}, data: { k: 1, g: 1, i: 0, s: 1 } }, { id: 'j5', from: { id: 'a' }, data: { k: 0, g: 1, i: 0, s: 1 } },
    { id: 'j6', from: { id: 'a' }, data: { k: '1', g: 1, i: 0, s: 1 } }, { id: 'j7', from: { id: 'a' }, data: { k: 1, g: 0 } },
    { id: 'j8', from: { id: 'a' }, data: { k: 1.5, g: 1, i: 0, s: 1 } }, { id: 'j9', from: { id: 'a' }, data: { k: 1, g: 1.2, i: 0, s: 1 } },
    { id: 'j10', from: { id: 'x'.repeat(500), alias: 'y'.repeat(500) }, data: { k: 1, g: 1, i: 0, s: 1 } }];
  let ttThrew = false;
  try { for (let i = 0; i < 300; i++) TT.ttRebuild(junk.concat([{ id: 'r' + i, from: { id: 'a' }, data: { k: i + 1, g: 1, i: '' + (i % 12), s: 1 } }]), 'a', true, 'b'); } catch (e) { ttThrew = true; }
  check('tictac bad input safe and ignored', !ttThrew && ttSig(TT.ttRebuild(junk.concat(game), 'a', true, 'b')) === ttSig(sa));
  // 200 random runs: random order, doubles, a late phone
  let ttPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0x51ed270b ^ Math.imul(gi + 1, 2654435761));
    const entries = [], k = { a: 0, b: 0 };
    let b = new Array(9).fill(''), turn = 'X', over = false;
    while (!over) {
      const who = turn === 'X' ? 'a' : 'b';
      k[who]++;
      const free = b.map((x, i) => x ? -1 : i).filter(i => i >= 0);
      const cell = free[Math.floor(r() * free.length)];
      const s = Math.ceil((9 - free.length + 1) / 2);
      entries.push(ttE(who, k[who] + (r() < 0.2 ? k[who === 'a' ? 'b' : 'a'] : 0), 1, cell, s));
      b[cell] = turn;
      for (const l of [[0, 1, 2], [3, 4, 5], [6, 7, 8], [0, 3, 6], [1, 4, 7], [2, 5, 8], [0, 4, 8], [2, 4, 6]]) if (b[l[0]] === turn && b[l[1]] === turn && b[l[2]] === turn) over = true;
      if (free.length === 1) over = true;
      turn = turn === 'X' ? 'O' : 'X';
    }
    if (r() < 0.4) {
      k.a++; k.b++; entries.push(ttA('a', k.a + r() * 3 | 0, 2));
      if (r() < 0.5) entries.push(ttA('b', k.b + r() * 3 | 0, 2));
      k.a++; entries.push(ttE('a', k.a, 2, 4, 1));
    }
    const base = entries.map(e => JSON.parse(JSON.stringify(e)));
    const shuffled = base.slice();
    for (let i = shuffled.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [shuffled[i], shuffled[j]] = [shuffled[j], shuffled[i]]; }
    const withDbl = shuffled.concat(shuffled.filter(() => r() < 0.4));
    const phoneA = TT.ttRebuild(withDbl, 'a', true, 'b');
    const phoneB = TT.ttRebuild(base.slice().reverse(), 'b', false, 'a');
    const lateStart = TT.ttRebuild([], 'b', false, 'a');
    const lateB = TT.ttRebuild(withDbl, 'b', false, 'a');
    const s1 = ttSig(phoneA);
    if (s1 === ttSig(phoneB) && s1 === ttSig(lateB) && lateStart.b.join('') === '' && phoneA.win?.p === phoneB.win?.p) ttPass++;
  }
  check('tictac 200 random runs order/doubles/late agree', ttPass === 200, `${ttPass}/200`);
}

// 4c. Draw together engine: set rebuild, batches, clear, bad input, 200 random runs
const DR = engineOf('draw.html', 'drRebuild');
const drSig = s => s.mk + '|' + s.g.join(',');
const drE = (who, k, d) => ({ id: who + '-' + k + '-' + d.length + '-' + d[0][0] + '-' + d[0][1], from: { id: who, alias: who.toUpperCase() }, data: { t: 'p', k, d }, at: k });
const drC = (who, k) => ({ id: who + '-c' + k, from: { id: who, alias: who.toUpperCase() }, data: { t: 'c', k }, at: k });
{
  const e = [
    { id: 'x1', from: { id: 'a', alias: 'Asha' }, data: { t: 'p', k: 1, d: [[0, 1], [1, 2], [2, 3]] }, at: 1 },
    { id: 'x2', from: { id: 'b', alias: 'Ben' }, data: { t: 'p', k: 2, d: [[1, 4], [255, 7]] }, at: 2 },
    { id: 'x3', from: { id: 'c', alias: 'Chitra' }, data: { t: 'c', k: 3 }, at: 3 },
    { id: 'x4', from: { id: 'a', alias: 'Asha' }, data: { t: 'p', k: 4, d: [[9, 5]] }, at: 4 }
  ];
  const s1 = DR.drRebuild(e);
  check('draw paint clear paint', s1.g[0] === 0 && s1.g[1] === 0 && s1.g[9] === 5 && s1.g[255] === 0 && s1.g.filter(x => x).length === 1 && s1.mk === 4, drSig(s1));
  check('draw order independent', drSig(DR.drRebuild(e.slice().reverse())) === drSig(s1));
  check('draw doubles ignored', drSig(DR.drRebuild([...e, ...e, e[1]])) === drSig(s1));
  check('draw late phone catches up', drSig(DR.drRebuild([])) === '0|' + new Array(256).fill(0).join(',') && drSig(DR.drRebuild(e)) === drSig(s1));
  check('draw names from entries', s1.nm.a === 'Asha' && s1.nm.b === 'Ben' && s1.nm.c === 'Chitra');
  const tie = [
    { id: 't1', from: { id: 'b', alias: 'Ben' }, data: { t: 'p', k: 1, d: [[5, 1]] }, at: 1 },
    { id: 't2', from: { id: 'a', alias: 'Asha' }, data: { t: 'p', k: 1, d: [[5, 2]] }, at: 1 }
  ];
  const st1 = DR.drRebuild(tie);
  check('draw same counter sorted by from.id then id', st1.g[5] === 1 && drSig(DR.drRebuild(tie.slice().reverse())) === drSig(st1), drSig(st1).slice(0, 20));
  const tie2 = [tie[0], { ...tie[0], id: 't0', data: { t: 'p', k: 1, d: [[7, 3]] } }];
  check('draw same from.id sorted by entry id', DR.drRebuild(tie2).g[7] === 3);
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"p","k":1,"d":[[0,1]]}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'p', k: 1, d: 'x' } }, { id: 'j3', from: { id: 'a' }, data: { t: 'p', k: 1, d: [] } },
    { id: 'j4', from: { id: 'a' }, data: { t: 'p', k: 1, d: [[0, 8]] } }, { id: 'j5', from: { id: 'a' }, data: { t: 'p', k: 1, d: [[-1, 1]] } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'p', k: 1, d: [[256, 1]] } }, { id: 'j7', from: { id: 'a' }, data: { t: 'p', k: 1, d: [[0, 1, 2]] } },
    { id: 'j8', from: { id: 'a' }, data: { t: 'p', k: 0, d: [[0, 1]] } }, { id: 'j9', from: { id: 'a' }, data: { t: 'p', k: 1.5, d: [[0, 1]] } },
    { id: 'j10', from: {}, data: { t: 'p', k: 1, d: [[0, 1]] } }, { id: 'j11', from: { id: 'a' }, data: { t: 'z', k: 1 } },
    { id: 'j12', from: { id: 'a' }, data: { t: 'p', k: 1, d: Array.from({ length: 81 }, () => [0, 1]) } }];
  let drThrew = false;
  try { for (let i = 0; i < 300; i++) DR.drRebuild(junk.concat([{ id: 'r' + i, from: { id: 'a' }, data: { t: 'p', k: i + 1, d: [[i % 256, i % 8]] } }])); } catch (err) { drThrew = true; }
  check('draw bad input safe and ignored', !drThrew && drSig(DR.drRebuild(junk.concat(e))) === drSig(s1));
  let drPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0x0d2a4b1f ^ Math.imul(gi + 1, 2654435761));
    const phones = ['a', 'b', 'c', 'd'].slice(0, 3 + Math.floor(r() * 2));
    const counters = {}, entries = [];
    for (const p of phones) counters[p] = 0;
    const steps = 5 + Math.floor(r() * 20);
    for (let s2 = 0; s2 < steps; s2++) {
      const p = phones[Math.floor(r() * phones.length)];
      counters[p]++;
      if (r() < 0.08) entries.push(drC(p, counters[p]));
      else {
        const d = [];
        const n = 1 + Math.floor(r() * 8);
        for (let i = 0; i < n; i++) d.push([Math.floor(r() * 256), Math.floor(r() * 8)]);
        entries.push(drE(p, counters[p], d));
      }
    }
    // late phone D joins at the end with a paint and catches up; some phones miss entries temporarily
    const base = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const full1 = DR.drRebuild(sh), full2 = DR.drRebuild(dbl);
    const lateStart = DR.drRebuild([]), lateAfter = DR.drRebuild(dbl);
    if (drSig(full1) === drSig(full2) && drSig(full1) === drSig(lateAfter) && drSig(lateStart) === '0|' + new Array(256).fill(0).join(',')) drPass++;
  }
  check('draw 200 random runs order/doubles/late agree', drPass === 200, `${drPass}/200`);
}

// 4d. Buzzer quiz engine: master, rounds, local times, ranking, scores, 200 random runs
const QZ = engineOf('quiz.html', 'qzRebuild');
const qzSig = s => JSON.stringify([s.mk, s.master, s.active, s.q, s.buzz, s.nround, Object.keys(s.sc).sort().map(k => [k, s.sc[k]])]);
const qzE = (who, k, data) => ({ id: who + '-' + k + '-' + JSON.stringify(data).length, from: { id: who, alias: who.toUpperCase() }, data: { k, ...data }, at: k });
{
  const base = [qzE('a', 1, { t: 'm' }), qzE('a', 2, { t: 'r', n: 1, q: 'Capital of France?' }),
    qzE('b', 3, { t: 'b', n: 1, ms: 1500 }), qzE('c', 4, { t: 'b', n: 1, ms: 900 }), qzE('d', 5, { t: 'b', n: 1, ms: 2200 })];
  const s1 = QZ.qzRebuild(base);
  check('quiz master round and ranking', s1.master === 'a' && s1.active === 1 && s1.q === 'Capital of France?' && s1.buzz.map(z => z.id).join('') === 'cbd' && s1.buzz[0].ms === 900, qzSig(s1));
  check('quiz order independent', qzSig(QZ.qzRebuild(base.slice().reverse())) === qzSig(s1));
  check('quiz doubles ignored', qzSig(QZ.qzRebuild([...base, ...base, base[2]])) === qzSig(s1));
  check('quiz late phone catches up', QZ.qzRebuild([]).active === 0 && qzSig(QZ.qzRebuild(base)) === qzSig(s1));
  check('quiz names from entries', s1.nm.a === 'A' && s1.nm.d === 'D');
  // two claims: sorted by counter, from.id, id
  const claims = [qzE('c', 1, { t: 'm' }), qzE('b', 1, { t: 'm' })];
  const sc1 = QZ.qzRebuild(claims);
  check('quiz first claim by sort wins', sc1.master === 'b' && QZ.qzRebuild(claims.slice().reverse()).master === 'b');
  // rounds only from master, highest active, bad ignored
  const rounds = [qzE('a', 1, { t: 'm' }), qzE('b', 2, { t: 'r', n: 1, q: 'Fake' }),
    qzE('a', 3, { t: 'r', n: 1, q: 'One' }), qzE('a', 4, { t: 'r', n: 2, q: '' }), qzE('a', 5, { t: 'r', n: 1, q: 'Late dup' })];
  const sr = QZ.qzRebuild(rounds);
  check('quiz rounds only from master and active highest', sr.master === 'a' && sr.active === 2 && sr.q === '' && sr.nround === 2, qzSig(sr));
  // master buzz ignored, unknown round buzz ignored
  const mb = [qzE('a', 1, { t: 'm' }), qzE('a', 2, { t: 'r', n: 1 }), qzE('a', 3, { t: 'b', n: 1, ms: 1 }), qzE('b', 4, { t: 'b', n: 7, ms: 2 }), qzE('b', 5, { t: 'b', n: 1, ms: 500 })];
  const sm = QZ.qzRebuild(mb);
  check('quiz master and unknown-round buzz ignored', sm.buzz.length === 1 && sm.buzz[0].id === 'b' && sm.sc.a === undefined, qzSig(sm));
  // duplicates from same buzzer keep smallest ms
  const dup = [qzE('a', 1, { t: 'm' }), qzE('a', 2, { t: 'r', n: 1 }), qzE('b', 3, { t: 'b', n: 1, ms: 800 }), qzE('b', 4, { t: 'b', n: 1, ms: 600 })];
  check('quiz duplicate buzz keeps smallest', QZ.qzRebuild(dup).buzz.length === 1 && QZ.qzRebuild(dup).buzz[0].ms === 600);
  // scores over several rounds
  const many = [qzE('a', 1, { t: 'm' }), qzE('a', 2, { t: 'r', n: 1 }),
    qzE('b', 3, { t: 'b', n: 1, ms: 100 }), qzE('c', 4, { t: 'b', n: 1, ms: 200 }), qzE('d', 5, { t: 'b', n: 1, ms: 300 }),
    qzE('a', 6, { t: 'r', n: 2 }),
    qzE('b', 7, { t: 'b', n: 2, ms: 500 }), qzE('c', 8, { t: 'b', n: 2, ms: 100 }), qzE('d', 9, { t: 'b', n: 2, ms: 200 })];
  const ss = QZ.qzRebuild(many);
  check('quiz scores over rounds', ss.sc.b === 4 && ss.sc.c === 5 && ss.sc.d === 3 && ss.buzz[0].id === 'c' && ss.nround === 2, JSON.stringify(ss.sc));
  check('quiz scores order independent', qzSig(QZ.qzRebuild(many.slice().reverse())) === qzSig(ss));
  // bad input
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"m","k":1}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'm', k: 0 } }, { id: 'j3', from: { id: 'a' }, data: { t: 'm', k: 1.5 } },
    { id: 'j4', from: {}, data: { t: 'm', k: 1 } }, { id: 'j5', from: { id: 'a' }, data: { t: 'r', k: 1, n: 0 } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'r', k: 1, n: 1000 } }, { id: 'j7', from: { id: 'a' }, data: { t: 'r', k: 1, n: 1, q: 5 } },
    { id: 'j8', from: { id: 'a' }, data: { t: 'r', k: 1, n: 1, q: 'x'.repeat(300) } }, { id: 'j9', from: { id: 'b' }, data: { t: 'b', k: 1, n: 1, ms: -1 } },
    { id: 'j10', from: { id: 'b' }, data: { t: 'b', k: 1, n: 1, ms: '5' } }, { id: 'j11', from: { id: 'b' }, data: { t: 'b', k: 1, n: 1, ms: 900000 } },
    { id: 'j12', from: { id: 'b' }, data: { t: 'x', k: 1 } }];
  let qzThrew = false;
  try { for (let i = 0; i < 300; i++) QZ.qzRebuild(junk.concat([{ id: 'r' + i, from: { id: 'b' }, data: { t: 'b', k: i + 1, n: 1, ms: i } }])); } catch (err) { qzThrew = true; }
  check('quiz bad input safe and ignored', !qzThrew && qzSig(QZ.qzRebuild(junk.concat(base))) === qzSig(s1));
  let qzPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0x717a3c09 ^ Math.imul(gi + 1, 2654435761));
    const phones = ['a', 'b', 'c', 'd'];
    const k = { a: 0, b: 0, c: 0, d: 0 }, entries = [];
    const nClaims = 1 + Math.floor(r() * 2);
    for (let i = 0; i < nClaims; i++) { const p = phones[Math.floor(r() * 4)]; k[p]++; entries.push(qzE(p, k[p], { t: 'm' })); }
    const master = QZ.qzRebuild(entries).master;
    const nRounds = 1 + Math.floor(r() * 5);
    for (let n = 1; n <= nRounds; n++) {
      k[master]++;
      entries.push(qzE(master, k[master], { t: 'r', n, q: r() < 0.5 ? '' : 'Question ' + n }));
      for (const p of phones) {
        if (p === master || r() < 0.2) continue;
        k[p]++;
        entries.push(qzE(p, k[p], { t: 'b', n, ms: Math.floor(r() * 5000) }));
        if (r() < 0.2) { k[p]++; entries.push(qzE(p, k[p], { t: 'b', n, ms: Math.floor(r() * 5000) })); }
      }
    }
    const base2 = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base2.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const rev = base2.slice().reverse();
    const a1 = QZ.qzRebuild(dbl), a2 = QZ.qzRebuild(base2), a3 = QZ.qzRebuild(rev), lateStart = QZ.qzRebuild([]), lateEnd = QZ.qzRebuild(dbl);
    if (qzSig(a1) === qzSig(a2) && qzSig(a1) === qzSig(a3) && qzSig(a1) === qzSig(lateEnd) && lateStart.active === 0) qzPass++;
  }
  check('quiz 200 random runs order/doubles/late agree', qzPass === 200, `${qzPass}/200`);
}

// 4e. Split the bill engine: equal split in paise, fewest payments, delete own, 200 random runs
const BL = engineOf('bill.html', 'billRebuild');
const blSig = s => JSON.stringify([s.mk, s.people, s.expenses, s.pays, s.paid, s.share, s.bal, s.total]);
const blCore = s => JSON.stringify([s.people, s.expenses, s.pays, s.paid, s.share, s.bal, s.total]);
const blJ = (who, k) => ({ id: who + 'j' + k, from: { id: who, alias: who.toUpperCase() }, data: { t: 'j', k }, at: k });
const blA = (who, k, n, id) => ({ id: id || (who + 'a' + k + n), from: { id: who, alias: who.toUpperCase() }, data: { t: 'a', k, n }, at: k });
const blE = (who, k, p, a, n, id) => ({ id: id || (who + 'e' + k), from: { id: who, alias: who.toUpperCase() }, data: { t: 'e', k, p, a, n }, at: k });
const blX = (who, k, r, id) => ({ id: id || (who + 'x' + k), from: { id: who, alias: who.toUpperCase() }, data: { t: 'x', k, r }, at: k });
function blCheck(pays, people, paid, share) {
  const net = {}; for (const p of people) net[p.id] = 0;
  for (const z of pays) { net[z.from] = (net[z.from] || 0) - z.a; net[z.to] = (net[z.to] || 0) + z.a; if (!(z.a > 0) || !(z.from in net) || !(z.to in net)) return false; }
  return people.every(p => net[p.id] === paid[p.id] - share[p.id]);
}
{
  const base = [blJ('a', 1), blJ('b', 2), blJ('c', 3), blJ('d', 4),
    blE('a', 5, 'a', 80000, 'Dinner'), blE('b', 6, 'b', 40000, 'Taxi')];
  const s1 = BL.billRebuild(base, 'a');
  check('bill equal split 4 phones', s1.total === 120000 && s1.share.a === 30000 && s1.paid.a === 80000 && s1.bal.a === 50000 && s1.bal.c === -30000 && s1.pays.length === 3 && blCheck(s1.pays, s1.people, s1.paid, s1.share), JSON.stringify(s1.pays));
  check('bill order independent', blSig(BL.billRebuild(base.slice().reverse(), 'a')) === blSig(s1));
  check('bill doubles ignored', blSig(BL.billRebuild([...base, ...base, base[4], base[0]], 'a')) === blSig(s1));
  check('bill late phone catches up', BL.billRebuild([], 'd').total === 0 && blSig(BL.billRebuild(base, 'd')) === blSig(s1));
  // phone-less person
  const withMum = [...base, blA('a', 7, 'Mum')];
  const sm = BL.billRebuild(withMum, 'a');
  check('bill phone-less person shares equally', sm.people.some(p => p.off && p.name === 'Mum') && sm.people.length === 5 && sm.share.a === 24000 && sm.share['o:mum'] === 24000 && sm.bal['o:mum'] === -24000 && sm.pays.length <= 4 && blCheck(sm.pays, sm.people, sm.paid, sm.share), JSON.stringify(sm.pays));
  check('bill added person order/doubles', blSig(BL.billRebuild([...withMum].reverse(), 'a')) === blSig(sm) && blSig(BL.billRebuild([...withMum, withMum[base.length]], 'a')) === blSig(sm));
  // remainder in whole paise
  const rem = [blJ('a', 1), blJ('b', 2), blJ('c', 3), blE('a', 4, 'a', 100, 'Tea')];
  const sr = BL.billRebuild(rem, 'a');
  const shares = Object.values(sr.share).sort((x, y) => y - x);
  check('bill remainder paise kept whole', shares.join(',') === '34,33,33' && shares.reduce((a, b) => a + b, 0) === 100 && blCheck(sr.pays, sr.people, sr.paid, sr.share), JSON.stringify(sr.share));
  // delete own entry only
  const del = [...base, blX('a', 7, 'ae5')];
  const sd = BL.billRebuild(del, 'a');
  check('bill delete own entry', sd.expenses.length === 1 && sd.expenses[0].id === 'be6' && sd.total === 40000 && sd.share.a === 10000, blSig(sd));
  const delOther = [...base, blX('b', 6, 'ae5')];
  check('bill cannot delete another phone entry', blSig(BL.billRebuild(delOther, 'a')) === blSig(s1));
  const delLate = [blX('a', 7, 'ae5'), ...base];
  check('bill delete applies from the set regardless of order', blSig(BL.billRebuild(delLate, 'a')) === blSig(sd));
  const delTwice = [...del, blX('a', 8, 'ae5'), blX('a', 9, 'nope')];
  check('bill delete doubles and unknown ref safe', blCore(BL.billRebuild(delTwice, 'a')) === blCore(sd));
  // all settled when one person pays only themselves? two people no debt if each paid own share
  const even = [blJ('a', 1), blJ('b', 2), blE('a', 3, 'a', 5000, 'A'), blE('b', 4, 'b', 5000, 'B')];
  const se = BL.billRebuild(even, 'a');
  check('bill even split needs no payments', se.pays.length === 0 && se.bal.a === 0 && se.bal.b === 0);
  // bad input and unknown payer ignored
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"j","k":1}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'a', a: 0 } }, { id: 'j3', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'a', a: -5 } },
    { id: 'j4', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'a', a: 12.5 } }, { id: 'j5', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'a', a: '500' } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'ghost', a: 500 } }, { id: 'j7', from: { id: 'a' }, data: { t: 'e', k: 1, p: 5, a: 500 } },
    { id: 'j8', from: { id: 'a' }, data: { t: 'a', k: 1, n: '' } }, { id: 'j9', from: { id: 'a' }, data: { t: 'a', k: 1, n: 7 } },
    { id: 'j10', from: { id: 'a' }, data: { t: 'x', k: 1, r: 'ae5' } }, { id: 'j11', from: {}, data: { t: 'j', k: 1 } },
    { id: 'j12', from: { id: 'a' }, data: { t: 'e', k: 0, p: 'a', a: 500 } }, { id: 'j13', from: { id: 'a' }, data: { t: 'a', k: 1, n: '   ' } },
    { id: 'j14', from: { id: 'a' }, data: { t: 'e', k: 1, p: 'a', a: 1e12 } }];
  let blThrew = false;
  try { for (let i = 0; i < 300; i++) BL.billRebuild(junk.concat([blE('a', i + 100, 'a', i + 1, 'x')]), 'a'); } catch (err) { blThrew = true; }
  check('bill bad input safe and ignored', !blThrew && blSig(BL.billRebuild(junk.concat(base), 'a')) === blSig(s1));
  let blPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0xb1115a7e ^ Math.imul(gi + 1, 2654435761));
    const phones = ['a', 'b', 'c', 'd'].slice(0, 3 + Math.floor(r() * 2));
    const k = {}, entries = [], expIds = { a: [], b: [], c: [], d: [] };
    for (const p of phones) { k[p] = 0; entries.push(blJ(p, ++k[p])); }
    const offs = [];
    if (r() < 0.6) { const n = 'Guest' + (gi % 3); offs.push('o:' + n.toLowerCase()); entries.push(blA(phones[0], ++k[phones[0]], n)); }
    const peopleIds = phones.map(x => x).concat(offs);
    const nExp = Math.floor(r() * 9);
    for (let i = 0; i < nExp; i++) {
      const who = phones[Math.floor(r() * phones.length)];
      const pay = peopleIds[Math.floor(r() * peopleIds.length)];
      k[who]++;
      const id = who + 'e' + gi + '-' + i;
      entries.push(blE(who, k[who], pay, 1 + Math.floor(r() * 100000), 'Bill ' + i, id));
      expIds[who].push(id);
    }
    // random own deletes
    for (const who of phones) {
      if (expIds[who].length && r() < 0.35) {
        const ref = expIds[who][Math.floor(r() * expIds[who].length)];
        entries.push(blX(who, ++k[who], ref));
      }
    }
    // foreign delete attempt
    if (r() < 0.2 && expIds.a.length) entries.push(blX('d', ++k.d, expIds.a[0]));
    const base2 = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base2.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const s1 = BL.billRebuild(dbl, 'a'), s2 = BL.billRebuild(base2.slice().reverse(), 'b'), s3 = BL.billRebuild(sh, 'c'), late = BL.billRebuild(dbl, 'd');
    const ok = blSig(s1) === blSig(s2) && blSig(s1) === blSig(s3) && blSig(s1) === blSig(late) &&
      s1.people.every(p => s1.paid[p.id] - s1.share[p.id] === s1.bal[p.id]) &&
      s1.pays.length <= Math.max(0, s1.people.length - 1) && blCheck(s1.pays, s1.people, s1.paid, s1.share) &&
      Object.values(s1.share).reduce((a, b) => a + b, 0) === s1.total;
    if (ok) blPass++;
  }
  check('bill 200 random runs order/doubles/late agree and settle', blPass === 200, `${blPass}/200`);
}

// 4f. Question board engine: notes, votes, answered, sort, 200 random runs
const BR = engineOf('board.html', 'boardRebuild');
const brSig = s => JSON.stringify([s.mk, s.list]);
const brName = who => who === 'a' ? 'Asha' : who === 'b' ? 'Ben' : who === 'c' ? 'Chitra' : 'Dev';
const brQ = (who, k, s, id) => ({ id: id || who + 'q' + k, from: { id: who, alias: brName(who) }, data: { t: 'q', k, s }, at: k });
const brV = (who, k, r, v, id) => ({ id: id || who + 'v' + k + '-' + r, from: { id: who, alias: brName(who) }, data: { t: 'v', k, r, v }, at: k });
const brA = (who, k, r, v, id) => ({ id: id || who + 'a' + k + '-' + r, from: { id: who, alias: brName(who) }, data: { t: 'a', k, r, v }, at: k });
{
  const base = [brQ('a', 1, 'Where is water?', 'n1'), brQ('b', 2, 'Sunset at 6?', 'n2'), brQ('c', 3, 'Bring snacks?', 'n3'),
    brV('b', 4, 'n1', 1), brV('c', 5, 'n1', 1), brV('a', 6, 'n1', 1), // author vote ignored
    brV('c', 7, 'n2', 1), brV('b', 8, 'n3', 1)];
  const s1 = BR.boardRebuild(base);
  check('board notes sorted by votes then order', s1.list.map(n => n.id).join(',') === 'n1,n2,n3' && s1.list[0].votes === 2 && s1.list[1].votes === 1 && s1.list[2].votes === 1 && s1.list[0].by === 'a' && s1.list[0].text === 'Where is water?', brSig(s1));
  check('board author cannot vote own note', s1.list[0].voters.join(',') === 'b,c' && s1.list[0].answered === 0);
  check('board order independent', brSig(BR.boardRebuild(base.slice().reverse())) === brSig(s1));
  check('board doubles ignored', brSig(BR.boardRebuild([...base, ...base, base[3], base[0]])) === brSig(s1));
  check('board late phone catches up', BR.boardRebuild([]).list.length === 0 && brSig(BR.boardRebuild(base)) === brSig(s1));
  check('board names from entries', s1.nm.a === 'Asha' && s1.nm.b === 'Ben' && s1.nm.c === 'Chitra');
  // vote back and re-vote: latest action per voter wins regardless of order
  const vb = [brQ('a', 1, 'Note one', 'n1'), brV('b', 2, 'n1', 1), brV('b', 3, 'n1', 0)];
  const svb = BR.boardRebuild(vb);
  check('board take vote back', svb.list[0].votes === 0 && svb.list[0].voters.length === 0);
  check('board vote back order/doubles', brSig(BR.boardRebuild(vb.slice().reverse())) === brSig(svb) && brSig(BR.boardRebuild([...vb, ...vb, vb[1]])) === brSig(svb));
  const rv = [brQ('a', 1, 'Note one', 'n1'), brV('b', 2, 'n1', 1), brV('b', 3, 'n1', 0), brV('b', 4, 'n1', 1)];
  check('board re-vote counted once', BR.boardRebuild(rv).list[0].votes === 1 && BR.boardRebuild(rv.slice().reverse()).list[0].voters.join('') === 'b');
  // equal votes fall back to order (k, from.id, id)
  const tie = [brQ('b', 2, 'Second', 'n2'), brQ('a', 2, 'First', 'n1')];
  const st1 = BR.boardRebuild(tie);
  check('board equal votes sorted by order', st1.list.map(n => n.id).join(',') === 'n1,n2' && brSig(BR.boardRebuild(tie.slice().reverse())) === brSig(st1));
  // starter marks answered / unmarks; unknown refs ignored
  const ans = [...base, brA('a', 9, 'n2', 1)];
  const sa = BR.boardRebuild(ans);
  check('board answered flag', sa.list.find(n => n.id === 'n2').answered === 1 && sa.list.find(n => n.id === 'n1').answered === 0);
  const unans = [...ans, brA('a', 10, 'n2', 0), brA('a', 11, 'ghost', 1)];
  check('board answered toggle and unknown ref ignored', BR.boardRebuild(unans).list.find(n => n.id === 'n2').answered === 0 && brSig(BR.boardRebuild(unans.slice().reverse())) === brSig(BR.boardRebuild(unans)));
  // 120-char limit and text trimming
  const long = [brQ('a', 1, 'x'.repeat(121), 'long'), brQ('b', 2, '  ' + 'y'.repeat(120) + '  ', 'max'), brQ('c', 3, '   ', 'empty'), brQ('d', 4, 'ok', 'ok')];
  const sl = BR.boardRebuild(long);
  check('board note length limits', sl.list.length === 2 && sl.list.some(n => n.id === 'max' && n.text.length === 120) && sl.list.some(n => n.id === 'ok'));
  // bad input safe and ignored
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"q","k":1,"s":"x"}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'q', k: 0, s: 'x' } }, { id: 'j3', from: { id: 'a' }, data: { t: 'q', k: 1.5, s: 'x' } },
    { id: 'j4', from: {}, data: { t: 'q', k: 1, s: 'x' } }, { id: 'j5', from: { id: 'a' }, data: { t: 'q', k: 1, s: 5 } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'q', k: 1 } }, { id: 'j7', from: { id: 'a' }, data: { t: 'v', k: 1, r: 'n1', v: 2 } },
    { id: 'j8', from: { id: 'a' }, data: { t: 'v', k: 1, r: 5, v: 1 } }, { id: 'j9', from: { id: 'a' }, data: { t: 'v', k: 1, r: 'n1' } },
    { id: 'j10', from: { id: 'a' }, data: { t: 'a', k: 1, r: 'n1', v: 'yes' } }, { id: 'j11', from: { id: 'a' }, data: { t: 'z', k: 1 } },
    { from: { id: 'a' }, data: { t: 'q', k: 2, s: 'no id' } }];
  let brThrew = false;
  try { for (let i = 0; i < 300; i++) BR.boardRebuild(junk.concat([brQ('a', i + 100, 'n' + i, 'r' + i)])); } catch (err) { brThrew = true; }
  check('board bad input safe and ignored', !brThrew && brSig(BR.boardRebuild(junk.concat(base))) === brSig(s1));
  let brPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0xb0a4d111 ^ Math.imul(gi + 1, 2654435761));
    const phones = ['a', 'b', 'c', 'd'].slice(0, 3 + Math.floor(r() * 2));
    const k = {}, notes = [], entries = [];
    for (const p of phones) k[p] = 0;
    const nNotes = 1 + Math.floor(r() * 10);
    for (let i = 0; i < nNotes; i++) {
      const who = phones[Math.floor(r() * phones.length)];
      k[who]++;
      const id = who + 'n' + gi + '-' + i;
      const text = 'Note ' + i + (r() < 0.2 ? ' ' + 'x'.repeat(20) : '');
      notes.push({ id, by: who });
      entries.push(brQ(who, k[who], text, id));
    }
    const nAct = Math.floor(r() * 25);
    for (let i = 0; i < nAct; i++) {
      const who = phones[Math.floor(r() * phones.length)];
      const note = notes[Math.floor(r() * notes.length)];
      k[who]++;
      if (r() < 0.75) entries.push(brV(who, k[who], note.id, r() < 0.55 ? 1 : 0, who + 'v' + gi + '-' + i));
      else entries.push(brA(who, k[who], note.id, r() < 0.6 ? 1 : 0, who + 'a' + gi + '-' + i));
    }
    const base2 = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base2.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const a1 = BR.boardRebuild(dbl), a2 = BR.boardRebuild(base2), a3 = BR.boardRebuild(base2.slice().reverse()), late = BR.boardRebuild(dbl);
    const orderOk = a1.list.every((n, i) => i === 0 || a1.list[i - 1].votes >= n.votes);
    const votesOk = a1.list.every(n => n.votes === n.voters.length && n.voters.every(v => v !== n.by));
    if (brSig(a1) === brSig(a2) && brSig(a1) === brSig(a3) && brSig(a1) === brSig(late) && orderOk && votesOk && BR.boardRebuild([]).list.length === 0) brPass++;
  }
  check('board 200 random runs order/doubles/late agree', brPass === 200, `${brPass}/200`);
}

// 4g. Trek kit engine: built-ins, add, claim/give back race, packed, 200 random runs
const TR = engineOf('trek.html', 'trekRebuild,TREK_BASE');
const trSig = s => JSON.stringify([s.mk, s.items]);
const trName = who => who === 'a' ? 'Asha' : who === 'b' ? 'Ben' : who === 'c' ? 'Chitra' : 'Dev';
const trI = (who, k, n, id) => ({ id: id || who + 'i' + k, from: { id: who, alias: trName(who) }, data: { t: 'i', k, n }, at: k });
const trC = (who, k, r, v, id) => ({ id: id || who + 'c' + k + '-' + r, from: { id: who, alias: trName(who) }, data: { t: 'c', k, r, v }, at: k });
const trP = (who, k, r, v, id) => ({ id: id || who + 'p' + k + '-' + r, from: { id: who, alias: trName(who) }, data: { t: 'p', k, r, v }, at: k });
{
  const s0 = TR.trekRebuild([]);
  check('trek starts with six items', s0.items.length === 6 && s0.items.every(i => i.builtin === 1 && i.by === '' && i.packed === 0) && s0.items.map(i => i.name.toLowerCase()).join(',') === 'tent,stove,water filter,first-aid kit,torch,rope', JSON.stringify(s0.items.map(i => i.name)));
  const base = [trI('a', 1, 'Map', 'map1'), trC('a', 2, 'b:tent', 1), trC('a', 3, 'b:tent', 0),
    trC('b', 4, 'b:stove', 1), trP('a', 5, 'b:stove', 1), trP('b', 6, 'b:stove', 0), trP('b', 7, 'b:rope', 1)];
  const s1 = TR.trekRebuild(base);
  const item = (s, id) => s.items.find(i => i.id === id);
  check('trek add item and names', s1.items.length === 7 && item(s1, 'map1').name === 'Map' && item(s1, 'map1').builtin === 0 && s1.nm.a === 'Asha' && s1.nm.b === 'Ben');
  check('trek claim give back packed', item(s1, 'b:tent').by === '' && item(s1, 'b:stove').by === 'b' && item(s1, 'b:stove').packed === 0 && item(s1, 'b:rope').packed === 1, trSig(s1));
  check('trek order independent', trSig(TR.trekRebuild(base.slice().reverse())) === trSig(s1));
  check('trek doubles ignored', trSig(TR.trekRebuild([...base, ...base, base[2], base[3]])) === trSig(s1));
  check('trek late phone catches up', TR.trekRebuild([]).items.length === 6 && trSig(TR.trekRebuild(base)) === trSig(s1));
  // two people take the same item at the same moment -> same holder on every phone
  const raceAB = [trC('a', 5, 'b:torch', 1, 'ra1'), trC('b', 5, 'b:torch', 1, 'rb1')];
  const r1 = TR.trekRebuild(raceAB), r2 = TR.trekRebuild(raceAB.slice().reverse());
  check('trek simultaneous claims agree', r1.items.find(i => i.id === 'b:torch').by !== '' && trSig(r1) === trSig(r2), r1.items.find(i => i.id === 'b:torch').by);
  const raceWinner = r1.items.find(i => i.id === 'b:torch').by;
  const raceGive = [...raceAB, trC(raceWinner, 6, 'b:torch', 0)];
  const rg = TR.trekRebuild(raceGive);
  check('trek winner gives back leaves item free', rg.items.find(i => i.id === 'b:torch').by === '' && trSig(TR.trekRebuild(raceGive.slice().reverse())) === trSig(rg));
  const loser = raceWinner === 'a' ? 'b' : 'a';
  const loserGive = [...raceAB, trC(loser, 6, 'b:torch', 0)];
  check('trek non-holder cannot release', TR.trekRebuild(loserGive).items.find(i => i.id === 'b:torch').by === raceWinner);
  const takeover = [...raceAB, trC(loser, 7, 'b:torch', 1)];
  check('trek later claim takes item deterministically', TR.trekRebuild(takeover).items.find(i => i.id === 'b:torch').by === loser && trSig(TR.trekRebuild(takeover.slice().reverse())) === trSig(TR.trekRebuild(takeover)));
  // packs toggle latest action; unknown refs ignored; name trimmed and capped
  const pk = [trP('a', 1, 'b:water', 1), trP('b', 2, 'b:water', 1), trP('a', 3, 'b:water', 0), trP('a', 4, 'ghost', 1), trI('b', 5, '  ' + 'z'.repeat(60) + '  ', 'long1')];
  const sp = TR.trekRebuild(pk);
  check('trek packed latest action and bad refs', sp.items.find(i => i.id === 'b:water').packed === 0 && sp.items.find(i => i.id === 'long1').name.length === 40);
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"i","k":1,"n":"x"}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'i', k: 0, n: 'x' } }, { id: 'j3', from: { id: 'a' }, data: { t: 'i', k: 1, n: 5 } },
    { id: 'j4', from: {}, data: { t: 'c', k: 1, r: 'b:tent', v: 1 } }, { id: 'j5', from: { id: 'a' }, data: { t: 'c', k: 1, r: 'b:tent', v: 2 } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'c', k: 1, r: 5, v: 1 } }, { id: 'j7', from: { id: 'a' }, data: { t: 'p', k: 1, r: 'b:tent', v: 'yes' } },
    { id: 'j8', from: { id: 'a' }, data: { t: 'x', k: 1 } }, { id: 'j9', from: { id: 'a' }, data: { t: 'i', k: 1, n: '   ' } },
    { from: { id: 'a' }, data: { t: 'i', k: 2, n: 'no id' } }];
  let trThrew = false;
  try { for (let i = 0; i < 300; i++) TR.trekRebuild(junk.concat([trI('a', i + 100, 'Item ' + i, 'r' + i)])); } catch (err) { trThrew = true; }
  check('trek bad input safe and ignored', !trThrew && trSig(TR.trekRebuild(junk.concat(base))) === trSig(s1));
  let trPass = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0x77ec4211 ^ Math.imul(gi + 1, 2654435761));
    const phones = ['a', 'b', 'c', 'd'].slice(0, 3 + Math.floor(r() * 2));
    const k = {}, entries = [], ids = ['b:tent', 'b:stove', 'b:water', 'b:firstaid', 'b:torch', 'b:rope'];
    for (const p of phones) k[p] = 0;
    const nAdd = Math.floor(r() * 5);
    for (let i = 0; i < nAdd; i++) {
      const who = phones[Math.floor(r() * phones.length)];
      k[who]++;
      const id = who + 'i' + gi + '-' + i;
      ids.push(id);
      entries.push(trI(who, k[who], 'Item ' + gi + '-' + i, id));
    }
    const steps = 4 + Math.floor(r() * 25);
    let sameK = null;
    for (let s = 0; s < steps; s++) {
      const who = phones[Math.floor(r() * phones.length)];
      const rId = ids[Math.floor(r() * ids.length)];
      if (r() < 0.09 && phones.length > 1) {
        // same-moment race: two phones post with the same k
        const other = phones.filter(p => p !== who)[0];
        const kv = Math.max(k[who], k[other]) + 1;
        k[who] = k[other] = kv;
        entries.push(trC(who, kv, rId, 1, who + 'race' + gi + '-' + s));
        entries.push(trC(other, kv, rId, 1, other + 'race' + gi + '-' + s));
        continue;
      }
      k[who]++;
      if (r() < 0.55) entries.push(trC(who, k[who], rId, r() < 0.6 ? 1 : 0, who + 'c' + gi + '-' + s));
      else entries.push(trP(who, k[who], rId, r() < 0.5 ? 1 : 0, who + 'p' + gi + '-' + s));
    }
    const base2 = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base2.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const a1 = TR.trekRebuild(dbl), a2 = TR.trekRebuild(base2), a3 = TR.trekRebuild(base2.slice().reverse()), late = TR.trekRebuild(dbl);
    const baseOk = a1.items.slice(0, 6).every(i => i.builtin === 1 && i.by === '') || a1.items.slice(0, 6).every(i => i.builtin === 1);
    const ownersOk = a1.items.every(i => !i.by || phones.includes(i.by));
    const packedOk = a1.items.every(i => i.packed === 0 || i.packed === 1);
    if (trSig(a1) === trSig(a2) && trSig(a1) === trSig(a3) && trSig(a1) === trSig(late) && baseOk && ownersOk && packedOk && TR.trekRebuild([]).items.length === 6) trPass++;
  }
  check('trek 200 random runs order/doubles/races agree', trPass === 200, `${trPass}/200`);
}

// 4h. Dots and Boxes engine: edges, boxes, bonus turn, turns, new game, 200 random games
const DB = engineOf('dots.html', 'dotsRebuild,dotsStart,dotsApply,dotsCheck');
const dbName = who => who === 'a' ? 'Asha' : 'Ben';
const dbSig = s => JSON.stringify([s.g, s.edges, s.boxes, s.turn, s.scores, s.over, s.winner, s.count, s.last]);
const dbE = (who, g, n, e, c, id) => ({ id: id || who + 'm' + g + '-' + n, from: { id: who, alias: dbName(who) }, data: { t: 'm', g, n, e, c }, at: n });
const dbN = (who, g) => ({ id: who + 'nw' + g, from: { id: who, alias: dbName(who) }, data: { t: 'nw', g }, at: g });
{
  // single box: edges 0,4,20,21 close box 0 (bottom-right player)
  let st = DB.dotsStart();
  const seq = [[0, 'a'], [4, 'b'], [20, 'a'], [21, 'b']];
  let log = [], n = 0, okRule = true;
  for (const [e, who] of seq) {
    n++;
    const p = who === 'a' ? 0 : 1;
    if (st.turn !== p) { okRule = false; break; }
    const nx = DB.dotsApply(st, e, p);
    if (!nx) { okRule = false; break; }
    log.push(dbE(who, 1, n, e, DB.dotsCheck(nx)));
    st = nx;
  }
  check('dots single box scores and keeps turn', okRule && st.boxes[0] === 2 && st.turn === 1 && DB.dotsRebuild(log, 'a', 'b').scores.join('') === '01' && DB.dotsRebuild(log, 'a', 'b').turn === 1, JSON.stringify(DB.dotsRebuild(log, 'a', 'b')));
  check('dots starter moves first', DB.dotsApply(DB.dotsStart(), 0, 1) === null && DB.dotsApply(DB.dotsStart(), 0, 0) !== null);
  // double box: shared edge 21 closes boxes 0 and 1 for player 0
  let sd = DB.dotsStart(), dn = 0, dlog = [];
  for (const e of [0, 4, 20, 1, 5, 22]) {
    const who = sd.turn === 0 ? 'a' : 'b', nx = DB.dotsApply(sd, e, sd.turn);
    dn++; dlog.push(dbE(who, 1, dn, e, DB.dotsCheck(nx))); sd = nx;
  }
  const dnext = DB.dotsApply(sd, 21, sd.turn);
  dn++; dlog.push(dbE(sd.turn === 0 ? 'a' : 'b', 1, dn, 21, DB.dotsCheck(dnext)));
  const dr = DB.dotsRebuild(dlog, 'a', 'b');
  check('dots one edge closes two boxes and keeps turn', dnext.boxes[0] === 1 && dnext.boxes[1] === 1 && dnext.turn === 0 && dr.scores.join('') === '20' && dr.turn === 0 && dr.count === 7, JSON.stringify(dr.scores));
  // occupied edge and wrong turn rejected
  check('dots illegal edge refused', DB.dotsApply(DB.dotsRebuild(dlog, 'a', 'b'), 0, 0) === null && DB.dotsApply(DB.dotsStart(), 40, 0) === null && DB.dotsApply(DB.dotsStart(), -1, 0) === null);
  const fakeTurn = dbE('b', 1, 1, 1, DB.dotsCheck(DB.dotsApply(DB.dotsStart(), 1, 0)));
  check('dots wrong-turn move ignored in rebuild', DB.dotsRebuild([fakeTurn], 'a', 'b').count === 0);
  const vMine = log.map(e => ({ ...e, mine: true })), vNot = log.map(e => ({ ...e, mine: false }));
  check('dots both views agree and order/doubles ignored', dbSig(DB.dotsRebuild(vMine, 'a', 'b')) === dbSig(DB.dotsRebuild(vNot, 'a', 'b')) &&
    dbSig(DB.dotsRebuild(log.slice().reverse(), 'a', 'b')) === dbSig(DB.dotsRebuild(log, 'a', 'b')) &&
    dbSig(DB.dotsRebuild([...log, ...log, log[1]], 'a', 'b')) === dbSig(DB.dotsRebuild(log, 'a', 'b')));
  check('dots late phone catches up', DB.dotsRebuild([], 'a', 'b').edges.every(x => x === 0) && dbSig(DB.dotsRebuild(log, 'a', 'b')) === dbSig(DB.dotsRebuild(dbl(log), 'a', 'b')));
  function dbl(x) { return [...x, ...x].reverse(); }
  // bad checksum ignored, missing move blocks later, new game resets
  const badC = [...log, dbE('b', 1, 5, 2, 'wrong', 'badc')];
  check('dots bad checksum ignored', DB.dotsRebuild(badC, 'a', 'b').count === 4);
  const gap = [log[0], log[2], log[3]];
  check('dots missing move waits', DB.dotsRebuild(gap, 'a', 'b').count === 1);
  const ng = [...log, dbN('b', 2), dbE('a', 2, 1, 3, DB.dotsCheck(DB.dotsApply(DB.dotsStart(), 3, 0)))];
  const sng = DB.dotsRebuild(ng, 'a', 'b');
  check('dots new game resets and old moves ignored', sng.g === 2 && sng.count === 1 && sng.boxes.every(x => x === 0) && sng.edges[3] === 1 && sng.scores.join('') === '00');
  // bad input safe
  const junk = [null, 1, 'x', [], {}, { id: 'j1', from: { id: 'a' }, data: '{"t":"nw","g":2}' },
    { id: 'j2', from: { id: 'a' }, data: { t: 'nw', g: 0 } }, { id: 'j3', from: { id: 'a' }, data: { t: 'nw', g: 10000 } },
    { id: 'j4', from: { id: 'eve' }, data: { t: 'nw', g: 5 } }, { id: 'j5', from: { id: 'a' }, data: { t: 'm', g: 1, n: 1, e: 40, c: 'x' } },
    { id: 'j6', from: { id: 'a' }, data: { t: 'm', g: 1, n: 1, e: 0, c: 'BAD!' } }, { id: 'j7', from: { id: 'a' }, data: { t: 'm', g: 1, n: 0, e: 0, c: 'x' } },
    { id: 'j8', from: {}, data: { t: 'm', g: 1, n: 2, e: 0, c: 'x' } }, { id: 'j9', from: { id: 'a' }, data: { t: 'z', g: 1 } },
    { id: 'j10', from: { id: 'a' }, data: { t: 'm', g: 1, n: 2, e: '0', c: 'x' } }];
  let dbThrew = false;
  try { for (let i = 0; i < 300; i++) DB.dotsRebuild(junk.concat([dbE('a', 1, 2, i % 40, 'x' + i)], 'a', 'b')); } catch (err) { dbThrew = true; }
  check('dots bad input safe and ignored', !dbThrew && dbSig(DB.dotsRebuild(junk.concat(log), 'a', 'b')) === dbSig(DB.dotsRebuild(log, 'a', 'b')) && DB.dotsRebuild(junk, 'a', 'b').g === 1);
  let dbPass = 0, draws = 0, wins = 0, bonusTurns = 0;
  for (let gi = 0; gi < 200; gi++) {
    const r = mulberry32(0xd075b0e5 ^ Math.imul(gi + 1, 2654435761));
    const entries = [];
    let st = DB.dotsStart(), n = 0, g = 1;
    const free = () => st.edges.map((x, i) => x ? -1 : i).filter(i => i >= 0);
    while (n < 40) {
      const who = st.turn === 0 ? 'a' : 'b';
      const es = free();
      const e = es[Math.floor(r() * es.length)];
      n++;
      const nx = DB.dotsApply(st, e, st.turn);
      if (!nx) break;
      entries.push(dbE(who, g, n, e, DB.dotsCheck(nx)));
      if (nx.turn === st.turn) bonusTurns++;
      st = nx;
      if (r() < 0.02) {
        // occasional bad/illegal/duplicate extra entry
        const bad = r() < 0.5 ? dbE(who, g, n, e, DB.dotsCheck(nx), 'bad' + gi + '-' + n) : dbE(who === 'a' ? 'b' : 'a', g, n + 1, e, 'zz', 'wt' + gi + '-' + n);
        entries.push(bad);
      }
    }
    // sometimes start a new game and play a few moves
    if (r() < 0.3) {
      const who = r() < 0.5 ? 'a' : 'b';
      entries.push(dbN(who, 2));
      st = DB.dotsStart(); n = 0; g = 2;
      const steps = 1 + Math.floor(r() * 8);
      for (let i = 0; i < steps; i++) {
        const es = st.edges.map((x, i2) => x ? -1 : i2).filter(i2 => i2 >= 0);
        if (!es.length) break;
        const e = es[Math.floor(r() * es.length)];
        const mover = st.turn === 0 ? 'a' : 'b';
        n++;
        const nx = DB.dotsApply(st, e, st.turn);
        entries.push(dbE(mover, g, n, e, DB.dotsCheck(nx)));
        st = nx;
      }
    }
    const base2 = entries.map(x => JSON.parse(JSON.stringify(x)));
    const sh = base2.slice();
    for (let i = sh.length - 1; i > 0; i--) { const j = Math.floor(r() * (i + 1)); [sh[i], sh[j]] = [sh[j], sh[i]]; }
    const dbl = sh.concat(sh.filter(() => r() < 0.3));
    const a1 = DB.dotsRebuild(dbl, 'a', 'b'), a2 = DB.dotsRebuild(base2, 'a', 'b'), a3 = DB.dotsRebuild(base2.slice().reverse(), 'a', 'b'), late = DB.dotsRebuild(dbl, 'a', 'b');
    const sum16 = !a1.over || a1.scores[0] + a1.scores[1] === 16;
    if (a1.over) { if (a1.winner === -1) draws++; else wins++; }
    const winnerOk = !a1.over || (a1.winner === -1 ? a1.scores[0] === a1.scores[1] : a1.scores[a1.winner] > a1.scores[1 - a1.winner]);
    const sigOk = dbSig(a1) === dbSig(a2) && dbSig(a1) === dbSig(a3) && dbSig(a1) === dbSig(late);
    if (sigOk && a1.g === g && a1.count === n && sum16 && winnerOk && DB.dotsRebuild([], 'a', 'b').count === 0) dbPass++;
  }
  check('dots 200 random games order/doubles/views agree', dbPass === 200, `${dbPass}/200 bonus=${bonusTurns} over=${wins + draws} wins=${wins} draws=${draws}`);
}

// 5. 200 random full games through a lossy, delayed, reordering, doubling bridge
function mulberry32(a) {
  return function () {
    a |= 0; a = a + 0x6D2B79F5 | 0;
    let t = Math.imul(a ^ a >>> 15, 1 | a);
    t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t;
    return ((t ^ t >>> 14) >>> 0) / 4294967296;
  };
}
function needResend(c, st, lo) {
  if (!lo) return false;
  const o = lo.obj;
  if (o.g !== st.g) return o.t === 'nw' && st.g < o.g;
  if (o.t === 'm') return st.moves.length < o.n || (st.moves.length === o.n && (st.over || st.pos.t !== c));
  if (o.t === 'nw') return st.moves.length === 0;
  if (o.t === 'rs') return true;
  if (o.t === 'do') return st.pending === c;
  if (o.t === 'da') return st.reason === 'draw';
  return false;
}
const GAMES = 200, DELAY_MAX = 3, LOSS = 0.20, DOUBLES = 0.20, REORDER = 0.50, RESEND_EVERY = 4, MAX_TRIES = 8;
const outcomes = { checkmate: 0, stalemate: 0, resign: 0, draw: 0 };
let gamesPassed = 0;
for (let gi = 0; gi < GAMES; gi++) {
  const rng = mulberry32(0x9e3779b9 ^ Math.imul(gi + 1, 2654435761));
  let step = 0, seq = 0, okGame = true, done = false;
  const lists = { w: [], b: [] }, cache = { w: null, b: null };
  const lastOwn = { w: null, b: null }, lastSend = { w: 0, b: 0 };
  const events = [], offered = { w: false, b: false }, decided = { w: null, b: null }, offerWait = { w: -1, b: -1 };
  const clone = o => JSON.parse(JSON.stringify(o));
  function getSt(c) {
    const L = lists[c];
    if (!cache[c] || cache[c].len !== L.length) cache[c] = { len: L.length, st: C.rebuild(L, c) };
    return cache[c].st;
  }
  function post(c, obj, isResend) {
    if (Buffer.byteLength(JSON.stringify(obj), 'utf8') > 380) { okGame = false; return; }
    if (!isResend) lastOwn[c] = { obj: clone(obj), tries: 0 };
    seq++;
    lists[c].push({ seq, mine: true, data: clone(obj), at: step });
    lastSend[c] = step;
    if (rng() < LOSS) return; // dropped by the radio; page resend must recover it
    let d = 1 + Math.floor(rng() * DELAY_MAX);
    if (rng() < REORDER) d += Math.floor(rng() * 5);
    const peer = c === 'w' ? 'b' : 'w';
    events.push({ at: step + d, to: peer, entry: { seq, mine: false, data: clone(obj), at: step } });
    if (rng() < DOUBLES) {
      events.push({ at: step + d + 1 + Math.floor(rng() * 3), to: peer, entry: { seq, mine: false, data: clone(obj), at: step } });
    }
  }
  function deliver() {
    const due = [];
    for (let i = events.length - 1; i >= 0; i--) {
      if (events[i].at <= step) { due.push(events.splice(i, 1)[0]); }
    }
    for (let i = due.length - 1; i > 0; i--) { // wrong order within the same tick
      const j = Math.floor(rng() * (i + 1));
      [due[i], due[j]] = [due[j], due[i]];
    }
    for (const ev of due) lists[ev.to].push(ev.entry);
  }
  function maybeResend(c) {
    const s = getSt(c);
    const lo = lastOwn[c];
    if (!lo || lo.tries >= MAX_TRIES) return false;
    if (step - lastSend[c] < RESEND_EVERY) return false;
    if (!needResend(c, s, lo)) return false;
    lo.tries++;
    post(c, lo.obj, true);
    return true;
  }
  for (step = 0; step < 6000 && !done; step++) {
    deliver();
    for (const c of ['w', 'b']) {
      let s = getSt(c);
      if (!s.over && s.pending && s.pending !== c) {
        if (decided[c] === null) decided[c] = rng() < 0.7;
        if (decided[c]) { post(c, { t: 'da', g: s.g, n: s.moves.length }, false); s = getSt(c); }
      }
      if (s.over) { maybeResend(c); continue; }
      if (s.pos.t !== c) { maybeResend(c); continue; }
      if (maybeResend(c)) continue;
      if (s.pending === c && offerWait[c] >= 0 && step - offerWait[c] < 12) continue;
      if (s.moves.length >= 110 || (s.moves.length >= 45 && rng() < 0.08)) {
        post(c, { t: 'rs', g: s.g }, false);
        continue;
      }
      if (!offered[c] && s.moves.length >= 6 && rng() < 0.05) {
        offered[c] = true;
        offerWait[c] = step;
        post(c, { t: 'do', g: s.g, n: s.moves.length }, false);
        continue;
      }
      const mv = s.legal[Math.floor(rng() * s.legal.length)];
      const np = C.make(s.pos, mv);
      post(c, { t: 'm', g: s.g, n: s.moves.length + 1, m: C.uci(mv), c: C.checkVal(np) }, false);
    }
    const sw = getSt('w'), sb = getSt('b');
    if (sw.over && sb.over && events.length === 0) {
      const same = sameState(sw, sb) && sw.pos.t === sb.pos.t && sw.pos.c === sb.pos.c &&
        sw.pos.ep === sb.pos.ep && sw.pos.b.join('') === sb.pos.b.join('') &&
        C.checkVal(sw.pos) === C.checkVal(sb.pos) && sw.pending === sb.pending;
      if (same) {
        done = true;
        outcomes[sw.reason] = (outcomes[sw.reason] || 0) + 1;
      }
    }
  }
  if (!done) { const a=getSt('w'),b=getSt('b'); okGame=false; console.log(`FAIL game ${gi}: did not finish/agree w=${a.reason}/${a.moves.length}/over=${a.over}/pend=${a.pending} b=${b.reason}/${b.moves.length}/over=${b.over}/pend=${b.pending} ev=${events.length} tries=${lastOwn.w&&lastOwn.w.tries}/${lastOwn.b&&lastOwn.b.tries}`); }
  if (okGame) gamesPassed++; else failures++;
}
check('random games', gamesPassed === GAMES, `${gamesPassed}/${GAMES} same final position ${JSON.stringify(outcomes)}`);

console.log(failures ? `FAILURES ${failures}` : 'ALL PASS');
process.exit(failures ? 1 : 0);
