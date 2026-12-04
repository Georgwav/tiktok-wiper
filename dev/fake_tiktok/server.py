import http.server, ssl, json, urllib.parse, sys, queue, threading, time
PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 443
CONTROL_PORT = 8081
ACTIONS = queue.Queue()
ITEMS = [str(7300000000000000000 + i) for i in range(1, 8)]  # 7 reposts, newest first
LOG = []
PAGE = """<!doctype html><html><body>
<script id="__UNIVERSAL_DATA_FOR_REHYDRATION__" type="application/json">
{"__DEFAULT_SCOPE__":{"webapp.app-context":{"user":{"uniqueId":"testuser","secUid":"SEC123","nickName":"Test"}}}}
</script>
<script>
// Simulates TikTok's signer: wraps fetch and adds X-Bogus to every API call.
const f = window.fetch;
window.fetch = function(u, init) { u = String(u); if (u.includes('/api/') || u.includes('/tiktok/')) u += (u.includes('?')?'&':'?') + 'X-Bogus=SIGNED' + Math.floor(Math.random()*1000); return f.call(this, u, init); };
// Like the real site, opening your profile is a full page load (a new document).
function openReposts() { location.href = '/@testuser?tab=reposts'; }
async function loadReposts() { await fetch('/api/repost/item_list/?secUid=SEC123&count=3&cursor=0&msToken=abc', {credentials:'include'}); }
if (location.search.includes('tab=reposts')) setTimeout(loadReposts, 300);
// The test harness plays the user by pushing JS through this event stream.
new EventSource('/__events').onmessage = (e) => { try { eval(e.data); } catch (err) { console.error(err); } };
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
        elif u.path == '/__events':
            self.send_response(200); self.send_header('content-type','text/event-stream'); self.send_header('cache-control','no-cache'); self.end_headers()
            try:
                while True:
                    try: js = ACTIONS.get(timeout=1); self.wfile.write(('data: ' + js + '\n\n').encode())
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
