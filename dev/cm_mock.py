#!/usr/bin/env python3
"""极简 cloud-mail 接口模拟服务，用于本地联调 cloud-mail-smtp。

仅实现桥接程序用到的接口：
  POST /api/login
  GET  /api/account/list
  GET  /api/email/list
  GET  /api/email/latest
  PUT  /api/email/read
  DELETE /api/email/delete
  POST /api/star/add
  DELETE /api/star/cancel
  POST /api/email/send
  GET  /api/setting/websiteConfig
  GET  /attachments/<file>
"""
import base64
import json
import os
import re
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

LOCK = threading.Lock()

STATE = {
    "accounts": [
        {"accountId": 1, "email": "admin@example.com", "name": "admin", "userId": 1, "allReceive": 1, "sort": 10, "isDel": 0},
        {"accountId": 2, "email": "alias@example.com", "name": "alias", "userId": 1, "allReceive": 1, "sort": 5, "isDel": 0},
    ],
    "emails": [
        {
            "emailId": 1, "sendEmail": "alice@ext.com", "name": "Alice", "toEmail": "admin@example.com",
            "toName": "admin", "accountId": 1, "userId": 1, "subject": "Hello from Alice",
            "text": "hi there", "content": "<div>hi there</div>", "type": 0, "status": 2,
            "unread": 0, "isDel": 0, "isStar": 0, "createTime": "2026-12-20 10:00:00",
            "messageId": "<msg1@ext.com>", "inReplyTo": "", "relation": "", "cc": "[]", "bcc": "[]",
            "attList": [],
        },
        {
            "emailId": 2, "sendEmail": "bob@ext.com", "name": "Bob", "toEmail": "admin@example.com",
            "toName": "admin", "accountId": 1, "userId": 1, "subject": "Report attached",
            "text": "see attached", "content": "<div>see attached</div>", "type": 0, "status": 2,
            "unread": 0, "isDel": 0, "isStar": 0, "createTime": "2026-12-21 11:30:00",
            "messageId": "<msg2@ext.com>", "inReplyTo": "<msg1@ext.com>", "relation": "",
            "cc": json.dumps([{"address": "cc@ext.com", "name": ""}]), "bcc": "[]",
            "attList": [
                {"attId": 21, "emailId": 2, "userId": 1, "accountId": 1, "key": "attachments/report.txt",
                 "filename": "report.txt", "mimeType": "text/plain", "size": 12, "type": 0, "status": 1}
            ],
        },
        {
            "emailId": 3, "sendEmail": "admin@example.com", "name": "admin", "toEmail": "",
            "toName": "", "accountId": 1, "userId": 1, "subject": "Sent mail",
            "text": "sent body", "content": "<div>sent body</div>", "type": 1, "status": 1,
            "unread": 0, "isDel": 0, "isStar": 0, "createTime": "2026-12-22 09:15:00",
            "messageId": "<sent3@example.com>", "inReplyTo": "", "relation": "",
            "recipient": json.dumps([{"address": "carol@ext.com", "name": ""}]),
            "cc": "[]", "bcc": "[]", "attList": [],
        },
        {
            "emailId": 4, "sendEmail": "dave@ext.com", "name": "Dave", "toEmail": "alias@example.com",
            "toName": "alias", "accountId": 2, "userId": 1, "subject": "Alias mail",
            "text": "alias body", "content": "<div>alias body</div>", "type": 0, "status": 2,
            "unread": 0, "isDel": 0, "isStar": 0, "createTime": "2026-12-23 08:00:00",
            "messageId": "<msg4@ext.com>", "inReplyTo": "", "relation": "",
            "cc": "[]", "bcc": "[]", "attList": [],
        },
    ],
    "atts": {"attachments/report.txt": b"report body\n"},
    "stars": set((3,)),
    "sent": [],       # 记录发信请求体
    "deleted": [],    # 记录删除调用
    "next_id": 100,
}


def ok(data=None):
    return {"code": 200, "message": "success", "data": data}


def public_email(e):
    out = dict(e)
    out["isStar"] = 1 if e["emailId"] in STATE["stars"] else 0
    return out


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):  # 安静（CM_MOCK_LOG=1 时打印请求，便于排查请求量）
        if os.environ.get("CM_MOCK_LOG") == "1":
            print(fmt % args, flush=True)

    def _json(self, obj, status=200):
        body = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def _read_body(self):
        n = int(self.headers.get("Content-Length", "0") or 0)
        raw = self.rfile.read(n) if n else b""
        try:
            return json.loads(raw) if raw else {}
        except Exception:
            return {}

    def _auth_ok(self):
        tok = self.headers.get("Authorization", "")
        if tok != "mock-jwt-token":
            self._json({"code": 401, "message": "未登录", "data": None})
            return False
        return True

    # ---------- GET ----------
    def do_GET(self):
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        if u.path == "/__state":
            return self._json({"sent": STATE["sent"], "deleted": STATE["deleted"], "emails": STATE["emails"], "stars": sorted(STATE["stars"])})
        if u.path == "/api/setting/websiteConfig":
            return self._json(ok({"r2Domain": "", "title": "mock"}))
        if u.path.startswith("/attachments/"):
            key = u.path.lstrip("/")
            data = STATE["atts"].get(key)
            if data is None:
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)
            return
        if not self._auth_ok():
            return
        with LOCK:
            if u.path == "/api/account/list":
                return self._json(ok(STATE["accounts"]))
            if u.path == "/api/email/list":
                kind = int(q.get("type", "0"))
                cursor = int(q.get("emailId", "0") or 0)
                asc = q.get("timeSort", "0") == "1"
                size = min(int(q.get("size", "50")), 50)
                full = q.get("full", "0") == "1"
                all_receive = q.get("allReceive", "1") == "1"
                account_id = int(q.get("accountId", "0") or 0)
                rows = [
                    e for e in STATE["emails"]
                    if e["type"] == kind and e["isDel"] == 0
                    and (all_receive or e["accountId"] == account_id)
                ]
                total = len(rows)
                if cursor:
                    rows = [e for e in rows if (e["emailId"] > cursor if asc else e["emailId"] < cursor)]
                rows.sort(key=lambda e: e["emailId"], reverse=not asc)
                rows = rows[:size]
                out = []
                for e in rows:
                    item = public_email(e)
                    if full:
                        item["attList"] = e.get("attList", [])
                    else:
                        # 模拟真实 emailBriefColumns（full=0）+ applyListText：
                        # 无正文（text/content 都被删除）、无附件与消息头字段，只有 listText
                        item.pop("attList", None)
                        item.pop("messageId", None)
                        item.pop("inReplyTo", None)
                        item.pop("relation", None)
                        raw_text = e.get("text") or ""
                        if not raw_text.strip():
                            raw_text = re.sub(r"\s+", " ", e.get("content") or "").strip()
                        item["listText"] = raw_text[:300]
                        item.pop("content", None)
                        item.pop("text", None)
                    out.append(item)
                return self._json(ok({"list": out, "total": total}))
            if u.path == "/api/email/latest":
                # 与真实 emailService.latest 一致：只收件、按 accountId/allReceive 过滤，
                # 降序 limit 50（无 count）。
                cursor = int(q.get("emailId", "0") or 0)
                all_receive = q.get("allReceive", "1") == "1"
                account_id = int(q.get("accountId", "0") or 0)
                rows = [
                    public_email(e) for e in STATE["emails"]
                    if e["type"] == 0 and e["emailId"] > cursor
                    and (all_receive or e["accountId"] == account_id)
                ]
                rows.sort(key=lambda e: e["emailId"], reverse=True)
                return self._json(ok(rows[:50]))
        self._json({"code": 404, "message": "not found", "data": None})

    # ---------- POST ----------
    def do_POST(self):
        u = urlparse(self.path)
        body = self._read_body()
        if u.path == "/__push":
            # 测试专用：往 mock 里塞一封新的收件（模拟外部投递），用来验证增量轮询
            with LOCK:
                STATE["next_id"] += 1
                eid = STATE["next_id"]
                STATE["emails"].append({
                    "emailId": eid,
                    "sendEmail": "ext@example.com",
                    "name": "ext",
                    "toEmail": "",
                    "toName": "",
                    "accountId": body.get("accountId", 1),
                    "userId": 1,
                    "subject": body.get("subject", "mock push"),
                    "text": "pushed body",
                    "content": "<p>pushed body</p>",
                    "recipient": json.dumps([{"address": "admin@example.com", "name": ""}]),
                    "cc": "",
                    "bcc": "",
                    "messageId": f"<push{eid}@example.com>",
                    "inReplyTo": "",
                    "relation": "",
                    "type": 0,
                    "status": 0,
                    "unread": 0,
                    "isDel": 0,
                    "createTime": "2026-12-24 00:00:00",
                    "attList": [],
                })
            return self._json(ok({"emailId": STATE["next_id"]}))
        if u.path == "/api/login":
            # 透传登录：接受几个测试账号（extra@example.com 故意不是任何邮箱账号，用于测单邮箱模式报错）
            login_users = {"admin@example.com", "alias@example.com", "extra@example.com"}
            if body.get("email") in login_users and body.get("password") == "secret":
                return self._json(ok({"token": "mock-jwt-token"}))
            return self._json({"code": 400, "message": "账号或密码错误", "data": None})
        if not self._auth_ok():
            return
        with LOCK:
            if u.path == "/api/email/send":
                STATE["sent"].append(body)
                STATE["next_id"] += 1
                eid = STATE["next_id"]
                rec = {
                    "emailId": eid,
                    "sendEmail": next((a["email"] for a in STATE["accounts"] if a["accountId"] == body.get("accountId")), "admin@example.com"),
                    "name": body.get("name", ""),
                    "toEmail": "",
                    "toName": "",
                    "accountId": body.get("accountId", 1),
                    "userId": 1,
                    "subject": body.get("subject", ""),
                    "text": body.get("text", ""),
                    "content": body.get("content", ""),
                    "recipient": json.dumps([{"address": a, "name": ""} for a in body.get("receiveEmail", [])]),
                    "cc": json.dumps([{"address": a, "name": ""} for a in body.get("ccEmail", [])]),
                    "bcc": json.dumps([{"address": a, "name": ""} for a in body.get("bccEmail", [])]),
                    "messageId": f"<sent{eid}@example.com>",
                    "inReplyTo": "",
                    "relation": "",
                    "type": 1,
                    "status": 1,
                    "unread": 0,
                    "isDel": 0,
                    "createTime": "2026-12-24 00:00:00",
                    "attList": [],
                }
                STATE["emails"].append(rec)
                return self._json(ok([rec]))
            if u.path == "/api/star/add":
                eid = int(body.get("emailId", 0))
                STATE["stars"].add(eid)
                return self._json(ok())
        self._json({"code": 404, "message": "not found", "data": None})

    # ---------- PUT ----------
    def do_PUT(self):
        u = urlparse(self.path)
        body = self._read_body()
        if not self._auth_ok():
            return
        with LOCK:
            if u.path == "/api/email/read":
                ids = body.get("emailIds", [])
                for e in STATE["emails"]:
                    if e["emailId"] in ids:
                        e["unread"] = 1
                return self._json(ok())
        self._json({"code": 404, "message": "not found", "data": None})

    # ---------- DELETE ----------
    def do_DELETE(self):
        u = urlparse(self.path)
        q = {k: v[0] for k, v in parse_qs(u.query).items()}
        if not self._auth_ok():
            return
        with LOCK:
            if u.path == "/api/email/delete":
                ids = [int(x) for x in q.get("emailIds", "").split(",") if x.strip()]
                STATE["deleted"].append(ids)
                STATE["emails"] = [e for e in STATE["emails"] if e["emailId"] not in ids]
                return self._json(ok())
            if u.path == "/api/star/cancel":
                eid = int(q.get("emailId", "0"))
                STATE["stars"].discard(eid)
                return self._json(ok())
        self._json({"code": 404, "message": "not found", "data": None})


if __name__ == "__main__":
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8899
    srv = ThreadingHTTPServer(("127.0.0.1", port), Handler)
    print(f"mock cloud-mail listening on 127.0.0.1:{port}", flush=True)
    srv.serve_forever()
