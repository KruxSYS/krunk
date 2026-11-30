// IDOR negative test and a rate-limit burst (audit 2026-11, M6). Staging only.
//   node server/e2e/idor.cjs http://dind:10017 stage-browser <seed state of account B> <account A id>
// Account B (a seeded account with a linked device, signed in with password + TOTP) aims every
// id/code route at account A's objects (devices, web sessions, records, keys, approvals). Every
// call must fail (403/404/400), and A's rows must be unchanged afterwards (read from the DB).
const { execFileSync } = require('child_process');
const crypto = require('crypto');
const fs = require('fs');
const [UPSTREAM, PROJECT, STATE, A] = process.argv.slice(2);
const ORIGIN = 'https://krunk.test';
const TS = 'XXXX.DUMMY.TOKEN.XXXX';
let fails = 0;
const ok = (c, what) => { console.log((c ? 'ok   ' : 'FAIL ') + what); if (!c) fails++; };
const sql = (q) => execFileSync('docker', ['exec', `${PROJECT}-db-1`, 'psql', '-U', 'krunk', '-d', 'krunk', '-XAtc', q]).toString().trim();
function session() {
  const s = { cookie: '', csrf: '' };
  s.call = async (method, path, body) => {
    const headers = { Origin: ORIGIN, 'User-Agent': 'Mozilla/5.0 idor.cjs' };
    if (body !== undefined) headers['Content-Type'] = 'application/json';
    if (s.cookie) headers.Cookie = s.cookie;
    if (s.csrf && method !== 'GET') headers['X-Krunk-CSRF'] = s.csrf;
    const r = await fetch(`${UPSTREAM}/api/v1/web/${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
    const set = r.headers.get('set-cookie');
    if (set) s.cookie = set.split(';')[0];
    let j = {}; try { j = await r.json(); } catch (e) { j = {}; }
    if (j && j.csrf) s.csrf = j.csrf;
    return { status: r.status, body: j, headers: r.headers };
  };
  return s;
}
async function dev(method, path, body, bearer) {
  const headers = { 'User-Agent': 'Krunk/0.30.2 (idor.cjs)' };
  if (body !== undefined) headers['Content-Type'] = 'application/json';
  if (bearer) headers.Authorization = `Bearer ${bearer}`;
  const r = await fetch(`${UPSTREAM}/api/v1/${path}`, { method, headers, body: body === undefined ? undefined : JSON.stringify(body) });
  let j = {}; try { j = await r.json(); } catch (e) { j = {}; }
  return { status: r.status, body: j, headers: r.headers };
}
function b32decode(s) { const A = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'; let bits = 0, buf = 0; const out = []; for (const c of s.replace(/[\s=]/g, '')) { buf = (buf << 5) | A.indexOf(c); bits += 5; if (bits >= 8) { bits -= 8; out.push((buf >> bits) & 255); } } return Buffer.from(out); }
function totp(secret) { const step = Math.floor(Date.now() / 30000); const m = Buffer.alloc(8); m.writeBigUInt64BE(BigInt(step)); const h = crypto.createHmac('sha1', b32decode(secret)).update(m).digest(); const o = h[h.length - 1] & 15; return String(((h.readUInt32BE(o) & 0x7fffffff) % 1000000)).padStart(6, '0'); }
const denied = (r) => [400, 403, 404, 409].includes(r.status);

(async () => {
  const st = JSON.parse(fs.readFileSync(STATE, 'utf8'));
  // A fresh TOTP step (the seed used earlier ones).
  while (Math.floor(Date.now() / 30000) <= (st.last_step || 0)) await new Promise((r) => setTimeout(r, 1000));
  const b = session();
  let li = await b.call('POST', 'login', { email: st.email, password: st.password, turnstile: TS, totp: totp(st.totp_secret) });
  if (li.status === 401) { // this step was used already (replay refused): the next one
    const s0 = Math.floor(Date.now() / 30000);
    while (Math.floor(Date.now() / 30000) <= s0) await new Promise((r) => setTimeout(r, 1000));
    li = await b.call('POST', 'login', { email: st.email, password: st.password, turnstile: TS, totp: totp(st.totp_secret) });
  }
  st.last_step = Math.floor(Date.now() / 30000);
  ok(li.status === 200, `B signs in (${li.status})`);
  const rf = await dev('POST', 'token/refresh', { refresh_token: st.refresh_kept });
  ok(rf.status === 200, `B's device token (${rf.status})`);
  st.refresh_kept = rf.body.refresh_token; fs.writeFileSync(STATE, JSON.stringify(st));
  const at = rf.body.access_token;

  // A's objects (real rows in the staging DB).
  const aDevice = sql(`SELECT id FROM devices WHERE account_id='${A}' AND revoked_at IS NULL LIMIT 1`);
  const aSession = sql(`SELECT id FROM web_sessions WHERE account_id='${A}' AND revoked_at IS NULL LIMIT 1`) || sql(`SELECT id FROM web_sessions WHERE account_id='${A}' LIMIT 1`);
  const aApproval = sql(`INSERT INTO approvals (id, account_id, new_device_id, step, commit_n, expires_at) VALUES (gen_random_uuid(), '${A}', '${aDevice}', 'requested', decode(repeat('00', 32), 'hex'), now() + interval '10 minutes') RETURNING id`).split('\n')[0];
  const snap = () => sql(`SELECT (SELECT count(*) FROM devices WHERE account_id='${A}' AND revoked_at IS NULL)||'|'||(SELECT string_agg(label, ',' ORDER BY id) FROM devices WHERE account_id='${A}')||'|'||(SELECT count(*) FROM web_sessions WHERE account_id='${A}' AND revoked_at IS NULL)||'|'||(SELECT count(*) FROM records WHERE account_id='${A}')||'|'||(SELECT md5(string_agg(md5(envelope::text), '' ORDER BY seq)) FROM records WHERE account_id='${A}')||'|'||(SELECT step FROM approvals WHERE id='${aApproval}')`);
  const before = snap();
  ok(!!aDevice && !!aSession && !!aApproval, 'A has a device, a web session and a pending approval');

  // Website routes with B's session (B re-auth is fresh after login).
  for (const [m, p, body] of [
    ['POST', `devices/${aDevice}/revoke`, {}],
    ['POST', `devices/${aDevice}/rename`, { label: 'pwned' }],
    ['POST', `sessions/${aSession}/revoke`, {}],
  ]) { const r = await b.call(m, p, body); ok(denied(r), `web ${m} ${p.replace(A, 'A')}: ${r.status}`); }
  const dl = await b.call('GET', 'devices'); ok(!JSON.stringify(dl.body).includes(aDevice), 'web devices list has none of A\'s');
  const sl = await b.call('GET', 'sessions'); ok(!JSON.stringify(sl.body).includes(aSession), 'web sessions list has none of A\'s');

  // Device routes with B's bearer.
  for (const [m, p, body] of [
    ['POST', `devices/${aDevice}/revoke`, {}],
    ['POST', `sessions/${aSession}/revoke`, {}],
    ['GET', `approvals/${aApproval}`, undefined],
    ['POST', `approvals/${aApproval}/respond`, { epk_a: 'AAAA', nonce_a: 'AAAA' }],
    ['POST', `approvals/${aApproval}/cancel`, {}],
  ]) { const r = await dev(m, p, body, at); ok(denied(r), `device ${m} ${p}: ${r.status}`); }
  const pull = await dev('GET', 'records?since=0&limit=1000', undefined, at);
  const aSeqs = new Set(sql(`SELECT seq FROM records WHERE account_id='${A}'`).split('\n'));
  const got = (pull.body.records || []).map((x) => String(x.seq));
  ok(pull.status !== 200 || got.every((s) => !aSeqs.has(s)) || got.length === 0, `records pull returns only B's (${pull.status}, ${got.length})`);
  for (const p of ['keys/head', 'keys/chain?kind=ak&after=0', 'keys/escrow', 'sync/state', 'approvals', 'devices']) {
    const r = await dev('GET', p, undefined, at);
    const txt = JSON.stringify(r.body);
    ok(!txt.includes(A) && !txt.includes(aDevice) && !txt.includes(aApproval), `device GET ${p}: ${r.status}, nothing of A`);
  }
  const wr = await dev('POST', 'records/batch', { writes: [] }, at);
  ok(wr.status !== 500, `records/batch by B touches only B (${wr.status})`);

  const after = snap();
  ok(before === after, 'A\'s devices, labels, sessions, records and approval are unchanged');
  sql(`DELETE FROM approvals WHERE id='${aApproval}'`);

  // Rate limit: a burst from one client hits 429 with Retry-After.
  let first429 = null;
  for (let i = 1; i <= 60 && !first429; i++) {
    const r = await dev('POST', 'link/authorize', { platform: 'windows', label: 'burst', client_version: '0.30.2' });
    if (r.status === 429) first429 = { i, retry: r.headers.get('retry-after'), body: r.body.error };
  }
  ok(!!first429, `link/authorize burst: 429 after ${first429 && first429.i} requests, Retry-After ${first429 && first429.retry}, ${first429 && first429.body}`);
  console.log(fails ? `${fails} problem(s)` : 'all ok');
  process.exit(fails ? 1 : 0);
})().catch((e) => { console.error(e); process.exit(2); });
