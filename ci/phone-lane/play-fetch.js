// Read-only Play Developer API helper for the phone lane (service account key on the lane host; no upload, no promotion).
//   node play-fetch.js latest TRACK            -> {"versionCode":N,"name":"0.2.0 (8)","status":"completed"} of the newest release on TRACK
//   node play-fetch.js download VC OUT.apk     -> Play's generated UNIVERSAL apk for that versionCode (the app as users get it)
// env: KEY (service account json), PKG (default solutions.errant.horcrux)
const fs = require('fs'), crypto = require('crypto');
const k = JSON.parse(fs.readFileSync(process.env.KEY || process.env.HOME + '/ssherpa-backend/secrets/play-service-account.json'));
const PKG = process.env.PKG || 'solutions.errant.horcrux';
const b64 = o => Buffer.from(typeof o === 'string' ? o : JSON.stringify(o)).toString('base64url');
async function token() {
  const now = Math.floor(Date.now() / 1000);
  const h = b64({ alg: 'RS256', typ: 'JWT' }), c = b64({ iss: k.client_email, scope: 'https://www.googleapis.com/auth/androidpublisher', aud: k.token_uri, iat: now, exp: now + 3000 });
  const s = crypto.createSign('RSA-SHA256').update(h + '.' + c).sign(k.private_key, 'base64url');
  const r = await fetch(k.token_uri, { method: 'POST', headers: { 'Content-Type': 'application/x-www-form-urlencoded' },
    body: 'grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=' + h + '.' + c + '.' + s });
  return (await r.json()).access_token;
}
const base = 'https://androidpublisher.googleapis.com/androidpublisher/v3/applications/' + PKG;
(async () => {
  const H = { Authorization: 'Bearer ' + await token() };
  if (process.argv[2] === 'latest') {
    const track = process.argv[3];
    const e = await (await fetch(`${base}/edits`, { method: 'POST', headers: { ...H, 'Content-Type': 'application/json' }, body: '{}' })).json();
    const t = await (await fetch(`${base}/edits/${e.id}/tracks/${track}`, { headers: H })).json();
    await fetch(`${base}/edits/${e.id}`, { method: 'DELETE', headers: H });   // read-only: the edit is never committed
    const rel = (t.releases || []).filter(r => r.status === 'completed' && (r.versionCodes || []).length)
      .map(r => ({ versionCode: Math.max(...r.versionCodes.map(Number)), name: r.name, status: r.status }))
      .sort((a, b) => b.versionCode - a.versionCode)[0];
    console.log(JSON.stringify(rel || null));
  } else if (process.argv[2] === 'download') {
    const vc = process.argv[3];
    const l = await (await fetch(`${base}/generatedApks/${vc}`, { headers: H })).json();
    const u = (l.generatedApks || []).flatMap(g => g.generatedUniversalApk ? [g.generatedUniversalApk] : [])[0];
    if (!u) { console.error('no universal apk for ' + vc + ': ' + JSON.stringify(l).slice(0, 300)); process.exit(1); }
    const r = await fetch(`${base}/generatedApks/${vc}/downloads/${u.downloadId}:download?alt=media`, { headers: H });
    if (!r.ok) { console.error('download failed ' + r.status); process.exit(1); }
    fs.writeFileSync(process.argv[4], Buffer.from(await r.arrayBuffer()));
    console.log('ok ' + r.status);
  } else { console.error('usage: play-fetch.js latest TRACK | download VC OUT'); process.exit(64); }
})().catch(e => { console.error(String(e)); process.exit(1); });
