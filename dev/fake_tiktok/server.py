import http.server, ssl, json, urllib.parse, sys, queue, threading, time
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 443
CONTROL_PORT = 8081
ACTIONS = queue.Queue()
ITEMS = [str(7300000000000000000 + i) for i in range(1, 8)]  # 7 reposts, newest first
LOG = []
GEN = 0
# Comments on 3 videos. 4 of them are by "testuser" (the fake logged-in user):
# two on V1 (one on page 2), one reply shown inline on V2, one on V3.
def C(cid, user, t, replies=None):
    return {"cid": cid, "text": "comment " + cid[-2:], "create_time": t, "user": {"unique_id": user, "sec_uid": "SEC123" if user == "testuser" else "X" + user}, "reply_comment": replies}
COMMENTS = {
  "7350000000000000001": [C("76000000000000000" + str(10 + i), "testuser" if i in (2, 6) else "someone" + str(i), 1700000000 + i * 100) for i in range(7)],
  "7350000000000000002": [C("7600000000000000020", "other", 1700000250, [C("7600000000000000021", "testuser", 1700000300)]), C("7600000000000000022", "other2", 1700000350)],
  "7350000000000000003": [C("7600000000000000031", "testuser", 1700000400)],
}
PAGE = """<!doctype html><html><body>
<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">
{"__DEFAULT_SCOPE__":{"webapp.app-context":{"user":{"uniqueId":"testuser","secUid":"SEC123","nickName":"Test"}}}}
</script>
<script>
// Simulates TikTok's signer: wraps fetch and adds X-Bogus to every API call.
const f = window.fetch;
// Like real TikTok, the comment list is NOT signed by a fetch hook: the web app
// signs it explicitly with byted_acrawler.frontierSign before sending.
window.fetch = function(u, init) { u = String(u); if ((u.includes('/api/') || u.includes('/tiktok/')) && !u.includes('/api/comment/list') && !u.includes('X-Bogus')) u += (u.includes('?')?'&':'?') + 'X-Bogus=SIGNED' + Math.floor(Math.random()*1000); return f.call(this, u, init); };
window.byted_acrawler = { frontierSign: (url) => ({ 'X-Bogus': 'FRONTIER' + Math.floor(Math.random()*1000) }) };
// Like the real site, the web app adds a second, internal signature (X-Gnarly)
// that the page does not hand out: replays by the app get an empty answer.
function appFetch(u) { const s = window.byted_acrawler.frontierSign(location.origin + u); return fetch(u + '&X-Bogus=' + s['X-Bogus'] + '&X-Gnarly=internal'); }
// Like the real site, opening your profile is a full page load (a new document).
function openReposts() { location.href = '/@testuser?tab=reposts'; }
async function loadReposts() { await fetch('/api/repost/item_list/?secUid=SEC123&count=3&cursor=0&msToken=abc', {credentials:'include'}); }
if (location.search.includes('tab=reposts')) setTimeout(loadReposts, 300);
// The test harness plays the user by pushing JS through this event stream.
new EventSource('/__events').onmessage = (e) => { try { eval(e.data); } catch (err) { console.error(err); } };
// Opening a video is a full page load; its comments load right after.
function openVideo(id) { location.href = '/@creator/video/' + id; }
const vm = location.pathname.match(/\/video\/(\d+)/);
// The video page: a <video>, and a scrollable comment list that loads the
// next page (3 comments) when scrolled to the bottom.
if (vm) window.addEventListener('DOMContentLoaded', () => {
  const v = document.createElement('video'); document.body.appendChild(v);
  const list = document.createElement('div'); list.setAttribute('data-e2e', 'comment-list');
  list.style.cssText = 'height:200px;overflow-y:auto'; document.body.appendChild(list);
  let cursor = 0, more = true, busy = false;
  async function load() {
    if (!more || busy) return; busy = true;
    const r = await appFetch('/api/comment/list/?aweme_id=' + vm[1] + '&count=3&cursor=' + cursor + '&aid=1988');
    const j = await r.json(); busy = false;
    for (const c of (j.comments || [])) { const d = document.createElement('div'); d.setAttribute('data-e2e', 'comment-level-1'); d.style.height = '120px'; d.textContent = c.text; list.appendChild(d); }
    cursor = j.cursor; more = !!j.has_more;
  }
  list.addEventListener('scroll', () => { if (list.scrollTop + list.clientHeight >= list.scrollHeight - 5) load(); });
  setTimeout(load, 300);
});
async function deleteComment(cid, vid) { history.pushState({}, '', '/@creator/video/' + vid); await fetch('/api/comment/delete/?aweme_id=' + vid + '&aid=1988', {method:'POST', headers:{'content-type':'application/x-www-form-urlencoded'}, body:'cid=' + cid + '&aweme_id=' + vid}); }
async function unrepost(id) { history.pushState({}, '', '/@someone/video/' + id); await fetch('/tiktok/v1/upvote/delete?item_id=' + id + '&aid=1988', {method:'POST', headers:{'content-type':'application/x-www-form-urlencoded','tt-csrf-token':'x'}, body:'item_id=' + id}); }
</script></body></html>"""
class H(http.server.BaseHTTPRequestHandler):
    def log_message(self, *a): pass
    def send_json(self, o):
        b = json.dumps(o).encode(); self.send_response(200); self.send_header('content-type','application/json'); self.send_header('content-length',str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_GET(self):
        u = urllib.parse.urlparse(self.path); q = urllib.parse.parse_qs(u.query)
        if u.path.startswith('/api/repost/item_list'):
            LOG.append(('LIST', self.path)); signed = 'X-Bogus' in q
            cur = int(q.get('cursor',['0'])[0]); n = int(q.get('count',['3'])[0])
            page = ITEMS[cur:cur+n]
            self.send_json({"statusCode":0 if signed else 10000, "itemList":[{"id":i,"desc":"video "+i[-2:],"createTime":1700000000-int(i[-2:])*86400,"author":{"uniqueId":"creator"+i[-1]}} for i in page], "cursor":str(cur+n), "hasMore": cur+n < len(ITEMS)})
        elif u.path.startswith('/api/comment/list'):
            LOG.append(('COMMENTS', self.path)); signed = 'X-Bogus' in q and 'X-Gnarly' in q
            vid = q.get('aweme_id',[''])[0]; cur = int(q.get('cursor',['0'])[0]); n = int(q.get('count',['20'])[0])
            allc = COMMENTS.get(vid, []); page = allc[cur:cur+n]
            if not signed:  # real TikTok answers an empty body here
                self.send_response(200); self.send_header('content-length','0'); self.end_headers(); return
            self.send_json({"status_code":0, "comments": page or None, "cursor": cur+n, "has_more": 1 if cur+n < len(allc) else 0, "total": len(allc)})
        elif u.path == '/__events':
            self.send_response(200); self.send_header('content-type','text/event-stream'); self.send_header('cache-control','no-cache'); self.end_headers()
            # Only the newest page (the one open now) gets the actions; streams of
            # pages that were navigated away from stop taking them.
            global GEN
            GEN += 1; mine = GEN
            try:
                while mine == GEN:
                    try:
                        js = ACTIONS.get(timeout=0.3)
                        if mine != GEN: ACTIONS.put(js); return
                        self.wfile.write(('data: ' + js + '\n\n').encode())
                    except queue.Empty: self.wfile.write(b': ping\n\n')
                    self.wfile.flush()
            except Exception: return
        elif u.path == '/__log':
            self.send_json({"items":ITEMS, "log":LOG})
        else:
            b = PAGE.encode(); self.send_response(200); self.send_header('content-type','text/html'); self.send_header('content-length',str(len(b))); self.end_headers(); self.wfile.write(b)
    def do_POST(self):
        u = urllib.parse.urlparse(self.path); q = urllib.parse.parse_qs(u.query)
        body = self.rfile.read(int(self.headers.get('content-length') or 0)).decode()
        if u.path.startswith('/tiktok/v1/upvote/delete'):
            LOG.append(('DELETE', self.path, body))
            iid = q.get('item_id',[''])[0]
            if 'X-Bogus' not in q: return self.send_json({"status_code":8,"status_msg":"unsigned"})
            if iid in ITEMS: ITEMS.remove(iid)
            self.send_json({"status_code":0})
        elif u.path.startswith('/api/comment/delete'):
            LOG.append(('DEL_COMMENT', self.path, body))
            if 'X-Bogus' not in q: return self.send_json({"status_code":8,"status_msg":"unsigned"})
            b = urllib.parse.parse_qs(body); cid = b.get('cid',[''])[0]; vid = q.get('aweme_id',[''])[0]
            lst = COMMENTS.get(vid, [])
            lst[:] = [c for c in lst if c['cid'] != cid]
            for c in lst:
                if c.get('reply_comment'): c['reply_comment'] = [r for r in c['reply_comment'] if r['cid'] != cid]
            self.send_json({"status_code":0})
        else: self.send_json({"status_code":0})
class Control(http.server.BaseHTTPRequestHandler):
    # Plain HTTP on 127.0.0.1:8081 — GET /act?js=<code> runs <code> in the fake TikTok page.
    def log_message(self, *a): pass
    def do_GET(self):
        q = urllib.parse.parse_qs(urllib.parse.urlparse(self.path).query)
        if 'js' in q: ACTIONS.put(q['js'][0])
        self.send_response(200); self.send_header('content-length','2'); self.end_headers(); self.wfile.write(b'ok')
threading.Thread(target=http.server.ThreadingHTTPServer(('127.0.0.1', CONTROL_PORT), Control).serve_forever, daemon=True).start()
s = http.server.ThreadingHTTPServer(('127.0.0.1', PORT), H)
ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); ctx.load_cert_chain('cert.pem','key.pem'); s.socket = ctx.wrap_socket(s.socket, server_side=True)
s.serve_forever()
