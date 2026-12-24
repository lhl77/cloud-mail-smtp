#!/usr/bin/env python3
"""cloud-mail-smtp 端到端联调脚本（需要先启动 /tmp/cm_mock.py 与 cloud-mail-smtp）。"""
import base64
import json
import socket
import ssl
import sys
import time
import urllib.request

MOCK = "http://127.0.0.1:8899"
IMAP_PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 1143
SMTP_PORT = int(sys.argv[2]) if len(sys.argv) > 2 else 1250
USE_TLS = "--tls" in sys.argv
IMAP_TLS_PORT = 1993
SMTP_TLS_PORT = 1465
SUBMISSION_PORT = 1587

FAILED = []


def check(cond, msg):
    if cond:
        print(f"  ok  - {msg}")
    else:
        print(f" FAIL - {msg}")
        FAILED.append(msg)


class LineConn:
    """带行缓冲的文本协议连接，支持 STARTTLS 升级。"""

    def __init__(self, host, port, tls=None, implicit_tls=False):
        raw = socket.create_connection((host, port), timeout=10)
        if implicit_tls:
            ctx = ssl.create_default_context()
            ctx.check_hostname = False
            ctx.verify_mode = ssl.CERT_NONE
            self.sock = ctx.wrap_socket(raw, server_hostname="localhost")
        else:
            self.sock = raw
        self.sock.settimeout(15)
        self.buf = b""

    def starttls(self):
        ctx = ssl.create_default_context()
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
        self.sock = ctx.wrap_socket(self.sock, server_hostname="localhost")
        self.buf = b""

    def send(self, line):
        if isinstance(line, str):
            line = line.encode()
        self.sock.sendall(line + b"\r\n")

    def send_raw(self, data):
        self.sock.sendall(data)

    def readline(self, timeout=15):
        self.sock.settimeout(timeout)
        while b"\n" not in self.buf:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("connection closed")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return line.rstrip(b"\r")

    def read_exact(self, n):
        while len(self.buf) < n:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise EOFError("connection closed")
            self.buf += chunk
        data, self.buf = self.buf[:n], self.buf[n:]
        return data

    def read_until_tag(self, tag, timeout=15):
        """读取直到某一行以 `tag ` 开头，返回所有行（含 literal）。"""
        lines = []
        while True:
            line = self.readline(timeout)
            # 处理 literal：行尾 `{n}` 时再读 n 字节
            while line.endswith(b"}") and b"{" in line:
                n = int(line[line.rfind(b"{") + 1 : -1].decode())
                data = self.read_exact(n)
                lines.append(line + b"\r\n" + data)
                # literal 之后同一响应继续读取剩余部分
                rest = self.readline(timeout)
                line = rest if not lines[-1].endswith(b")") else rest
                break
            lines.append(line)
            if line.startswith(tag.encode() + b" "):
                return lines

    def close(self):
        try:
            self.sock.close()
        except Exception:
            pass


def mock_state():
    with urllib.request.urlopen(MOCK + "/__state") as r:
        return json.loads(r.read())


# ---------------- IMAP ----------------

def test_imap():
    print("== IMAP 基础流程 ==")
    c = LineConn("127.0.0.1", IMAP_PORT)
    greeting = c.readline()
    check(greeting.startswith(b"* OK"), f"问候语正常: {greeting[:60]!r}")
    check(b"STARTTLS" not in greeting, "未配置证书时不广告 STARTTLS")

    c.send('a1 LOGIN "bridge" "s3cret"')
    lines = c.read_until_tag("a1")
    check(lines[-1].startswith(b"a1 OK"), "LOGIN 成功")

    c.send("a2 CAPABILITY")
    lines = c.read_until_tag("a2")
    check(any(b"IMAP4rev1" in l for l in lines), "CAPABILITY 含 IMAP4rev1")

    c.send('a3 SELECT "INBOX"')
    lines = c.read_until_tag("a3")
    joined = b"\n".join(lines)
    check(b"* 2 EXISTS" in joined, "INBOX 有 2 封邮件")
    check(b"UIDVALIDITY 1" in joined and b"READ-WRITE" in joined, "SELECT 返回 UIDVALIDITY / READ-WRITE")

    c.send("a4 UID FETCH 1:* (FLAGS UID RFC822.SIZE ENVELOPE BODYSTRUCTURE)")
    lines = c.read_until_tag("a4")
    joined = b"\n".join(lines)
    check(joined.count(b"* ") >= 2 and b"UID 1" in joined and b"UID 2" in joined, "UID FETCH 返回 UID 1,2")
    check(b"ENVELOPE (" in joined and b"BODYSTRUCTURE" in joined, "含 ENVELOPE / BODYSTRUCTURE")
    check(b'"Report attached"' in joined, "ENVELOPE 带主题")
    check(b"RFC822.SIZE" in joined, "含 RFC822.SIZE")

    # 读取正文（非 PEEK → 标记已读）
    c.send("a5 UID FETCH 1 (BODY[])")
    lines = c.read_until_tag("a5")
    joined = b"\n".join(lines)
    check(b"hi there" in joined, "BODY[] 含正文")
    check(b"In-Reply-To" not in joined, "无 In-Reply-To 时不输出该头")
    check(b"message/alternative" not in joined or b"multipart/alternative" in joined, "正文结构为 multipart/alternative")

    # 附件邮件
    c.send("a6 UID FETCH 2 (BODY.PEEK[])")
    lines = c.read_until_tag("a6")
    joined = b"\n".join(lines)
    check(b"report.txt" in joined, "BODY[] 含附件名")
    check(b"cmVwb3J0IGJvZHkK" in joined, "BODY[] 含附件 base64 内容")
    check(b"multipart/mixed" in joined, "含 multipart/mixed")

    # 只取头部
    c.send("a7 UID FETCH 2 (BODY.PEEK[HEADER.FIELDS (SUBJECT FROM)]<0.1000>)")
    lines = c.read_until_tag("a7")
    joined = b"\n".join(lines)
    check(b"Subject: Report attached" in joined, "HEADER.FIELDS 返回 Subject")
    check(b"From: Bob <bob@ext.com>" in joined, "HEADER.FIELDS 返回 From")
    check(b"Date:" not in joined, "HEADER.FIELDS 过滤掉 Date")
    check(b"BODY[HEADER.FIELDS (SUBJECT FROM)]<0>" in joined, "响应带 partial 偏移标记")

    # 搜索
    c.send('a8 UID SEARCH SUBJECT "Hello"')
    lines = c.read_until_tag("a8")
    check(lines[0] == b"* SEARCH 1", f"UID SEARCH SUBJECT 命中 1: {lines[0]!r}")

    c.send("a9 UID SEARCH UNSEEN")
    lines = c.read_until_tag("a9")
    check(lines[0] == b"* SEARCH 2", f"UID SEARCH UNSEEN 命中 2（1 已在上一步标已读）: {lines[0]!r}")

    # 标记已读
    c.send("a10 UID STORE 2 +FLAGS (\\Seen)")
    lines = c.read_until_tag("a10")
    check(b"FLAGS (\\Seen)" in b"\n".join(lines), "STORE +FLAGS 返回新标志")
    st = mock_state()
    emails = {e["emailId"]: e for e in st["emails"]}
    check(emails[2]["unread"] == 1, "已读已写回 cloud-mail")

    # 星标
    c.send("a11 UID STORE 2 +FLAGS (\\Flagged)")
    lines = c.read_until_tag("a11")
    check(b"\\Flagged" in b"\n".join(lines), "STORE +FLAGS 星标成功")
    st = mock_state()
    check(2 in st["stars"], "星标已写回 cloud-mail")

    # 已读邮件 FETCH 时应带 \Seen
    c.send("a12 UID FETCH 2 (FLAGS)")
    lines = c.read_until_tag("a12")
    check(b"\\Seen" in b"\n".join(lines) and b"\\Flagged" in b"\n".join(lines), "FLAGS 同时含 \\Seen 与 \\Flagged")

    # 删除 + EXPUNGE
    c.send("a13 UID STORE 2 +FLAGS (\\Deleted)")
    lines = c.read_until_tag("a13")
    check(b"\\Deleted" in b"\n".join(lines), "标记 \\Deleted")
    c.send("a14 UID EXPUNGE 2")
    lines = c.read_until_tag("a14")
    check(b"* 2 EXPUNGE" in b"\n".join(lines), "UID EXPUNGE 返回 EXPUNGE")
    st = mock_state()
    check(any(2 in r for r in st["deleted"]), "删除已调用 cloud-mail")
    check(all(e["emailId"] != 2 for e in st["emails"]), "mock 中邮件已删除")

    # STATUS
    c.send("a15 STATUS INBOX (MESSAGES UNSEEN UIDNEXT UIDVALIDITY)")
    lines = c.read_until_tag("a15")
    joined = b"\n".join(lines)
    check(b"MESSAGES 1" in joined and b"UIDNEXT 2" in joined, f"STATUS 正确: {joined[-80:]!r}")

    # LIST
    c.send('a16 LIST "" "*"')
    lines = c.read_until_tag("a16")
    joined = b"\n".join(lines)
    check(b'"INBOX"' in joined and b'"Sent"' in joined, "LIST 返回 INBOX 与 Sent")

    c.send('a17 LIST "" "inbox"')
    lines = c.read_until_tag("a17")
    check(b'"INBOX"' in b"\n".join(lines), "LIST 大小写不敏感匹配")

    # 不支持的文件夹操作
    c.send('a18 CREATE "Drafts"')
    check(b"a18 NO" in c.read_until_tag("a18")[-1], "CREATE 被拒绝")
    c.send('a19 APPEND "INBOX"')
    check(b"a19 NO" in c.read_until_tag("a19")[-1], "APPEND 被拒绝")

    # 错误密码
    c2 = LineConn("127.0.0.1", IMAP_PORT)
    c2.readline()
    c2.send('b1 LOGIN "bridge" "wrong"')
    check(b"b1 NO" in c2.read_until_tag("b1")[-1], "错误密码被拒绝")
    c2.send("b2 SELECT INBOX")
    check(b"b2 NO" in c2.read_until_tag("b2")[-1], "未登录不能 SELECT")
    c2.close()

    # 另一条连接写入，IDLE 连接应收到 FETCH FLAGS
    print("== IMAP IDLE ==")
    other = LineConn("127.0.0.1", IMAP_PORT)
    other.readline()
    other.send('o1 LOGIN "bridge" "s3cret"')
    other.read_until_tag("o1")
    other.send('o2 SELECT "INBOX"')
    other.read_until_tag("o2")

    c.send("a20 IDLE")
    cont = c.readline()
    check(cont.startswith(b"+ idling"), f"IDLE 得到 + idling: {cont!r}")

    other.send("o3 UID STORE 1 +FLAGS (\\Flagged)")
    other.read_until_tag("o3")

    got = c.readline(timeout=10)
    check(b"FETCH" in got and b"\\Flagged" in got and b"UID 1" in got, f"IDLE 收到标志变化: {got!r}")
    c.send("DONE")
    check(b"a20 OK" in c.read_until_tag("a20")[-1], "IDLE 以 DONE 结束")

    # SELECT Sent，验证 SMTP 发信后的 EXISTS 推送
    c.send('a21 SELECT "Sent"')
    lines = c.read_until_tag("a21")
    check(b"* 1 EXISTS" in b"\n".join(lines), "Sent 初始 1 封")

    c.send("a22 IDLE")
    check(c.readline().startswith(b"+ idling"), "Sent 上 IDLE 正常")

    # SMTP 发信测试
    print("== SMTP 发信（站内 mock）==")
    test_smtp()

    # 发信后 Sent 应出现新邮件（通过刷新推送）
    seen_new = False
    deadline = time.time() + 10
    while time.time() < deadline:
        try:
            line = c.readline(timeout=2)
        except socket.timeout:
            break
        if b"EXISTS" in line:
            seen_new = True
            break
    check(seen_new, "发信后 Sent 中通过刷新收到 EXISTS")
    c.send("DONE")
    check(b"a22 OK" in c.read_until_tag("a22")[-1], "IDLE 以 DONE 结束")

    c.send("a23 LOGOUT")
    lines = c.read_until_tag("a23")
    check(any(b"BYE" in l for l in lines), "LOGOUT 返回 BYE")
    c.close()
    other.close()


def test_smtp():
    c = LineConn("127.0.0.1", SMTP_PORT, implicit_tls=USE_TLS)
    check(c.readline().startswith(b"220"), "SMTP 问候 220")

    c.send("EHLO test.local")
    lines = []
    while True:
        l = c.readline()
        lines.append(l)
        if l.startswith(b"250 ") or not l.startswith(b"250-"):
            break
    joined = b"\n".join(lines)
    check(b"AUTH PLAIN LOGIN" in joined, "EHLO 广告 AUTH PLAIN LOGIN")
    check(b"STARTTLS" not in joined, "明文模式且未配置证书时不广告 STARTTLS")

    # 未认证不能发信
    c.send("MAIL FROM:<admin@example.com>")
    check(b"530" in c.readline(), "未认证 MAIL 返回 530")

    # 错误密码
    bad = base64.b64encode(b"\x00bridge\x00wrong").decode()
    c.send(f"AUTH PLAIN {bad}")
    check(b"535" in c.readline(), "错误密码返回 535")

    good = base64.b64encode(b"\x00bridge\x00s3cret").decode()
    c.send(f"AUTH PLAIN {good}")
    check(b"235" in c.readline(), "AUTH PLAIN 成功")

    c.send("MAIL FROM:<admin@example.com>")
    check(b"250" in c.readline(), "MAIL FROM 成功")
    c.send("RCPT TO:<bob@ext.com>")
    check(b"250" in c.readline(), "RCPT TO bob 成功")
    c.send("RCPT TO:<cc@ext.com>")
    check(b"250" in c.readline(), "RCPT TO cc 成功")
    c.send("RCPT TO:<secret@ext.com>")
    check(b"250" in c.readline(), "RCPT TO secret 成功")

    c.send("DATA")
    check(b"354" in c.readline(), "DATA 返回 354")

    body = """From: Admin <admin@example.com>
To: Bob <bob@ext.com>
Cc: cc@ext.com
Subject: =?UTF-8?B?5rWL6K+VIFNNVFAg5Y+R5L+h?=
In-Reply-To: <msg1@ext.com>
MIME-Version: 1.0
Content-Type: multipart/mixed; boundary="BOUND"

--BOUND
Content-Type: text/plain; charset=utf-8

hello smtp 你好
..dotline
--BOUND
Content-Type: text/html; charset=utf-8

<b>hello smtp 你好</b>
--BOUND
Content-Type: text/plain; name="att.txt"
Content-Disposition: attachment; filename="att.txt"
Content-Transfer-Encoding: base64

aGVsbG8gYXR0YWNobWVudA==
--BOUND--
.
""".encode("utf-8")
    c.send_raw(body)
    resp = c.readline()
    check(resp.startswith(b"250"), f"DATA 提交成功: {resp!r}")

    # From 非用户账号 → 回退
    c.send("RSET")
    c.readline()
    c.send("MAIL FROM:<nobody@other.com>")
    check(b"250" in c.readline(), "MAIL FROM 非本人账号被接受（回退）")
    c.send("RCPT TO:<dave@ext.com>")
    check(b"250" in c.readline(), "RCPT TO dave 成功")
    c.send("DATA")
    c.readline()
    c.send_raw(b"From: nobody@other.com\r\nTo: dave@ext.com\r\nSubject: fallback\r\n\r\nfallback body\r\n.\r\n")
    check(b"250" in c.readline(), "回退发信成功")

    c.send("QUIT")
    check(c.readline().startswith(b"221"), "QUIT 返回 221")
    c.close()

    st = mock_state()
    sent = st["sent"]
    check(len(sent) == 2, f"mock 收到 2 次发信请求: {len(sent)}")
    first = sent[0]
    check(first["accountId"] == 1, f"accountId=1: {first.get('accountId')}")
    check(first["receiveEmail"] == ["bob@ext.com"], f"receiveEmail: {first.get('receiveEmail')}")
    check(first["ccEmail"] == ["cc@ext.com"], f"ccEmail: {first.get('ccEmail')}")
    check(first["bccEmail"] == ["secret@ext.com"], f"bccEmail 由信封收件人推导: {first.get('bccEmail')}")
    check(first["subject"] == "测试 SMTP 发信", f"subject 解码: {first.get('subject')!r}")
    check("hello smtp 你好" in first["text"], f"text 提取: {first.get('text')!r}")
    check("\n.dotline" in first["text"], f"dot-stuffing 还原: {first.get('text')!r}")
    check("<b>hello smtp 你好</b>" in first["content"], "content 提取 HTML")
    check(first["sendType"] == "reply" and first.get("emailId") == 1, f"回复语义: {first.get('sendType')} / {first.get('emailId')}")
    check(len(first["attachments"]) == 1 and first["attachments"][0]["filename"] == "att.txt", "附件解析")
    check(first["attachments"][0]["content"] == "aGVsbG8gYXR0YWNobWVudA==", "附件 base64 内容")
    check(first["attachments"][0]["contentType"] == "text/plain", "附件 mime")
    second = sent[1]
    check(second["accountId"] == 1 and second["receiveEmail"] == ["dave@ext.com"], "回退发信使用第一个账号")
    check(second.get("attachments", []) == [], "无附件")


def test_tls():
    print("== TLS / STARTTLS ==")
    # 隐式 TLS IMAP
    c = LineConn("127.0.0.1", IMAP_TLS_PORT, implicit_tls=True)
    g = c.readline()
    check(g.startswith(b"* OK") and b"STARTTLS" not in g, "IMAP 993 隐式 TLS 正常")
    c.send('t1 LOGIN "bridge" "s3cret"')
    check(b"t1 OK" in c.read_until_tag("t1")[-1], "TLS 下 LOGIN 成功")
    c.send("t2 SELECT INBOX")
    check(b"t2 OK" in c.read_until_tag("t2")[-1], "TLS 下 SELECT 成功")
    c.send("t3 LOGOUT")
    c.read_until_tag("t3")
    c.close()

    # 明文端口 + STARTTLS 升级
    c = LineConn("127.0.0.1", IMAP_PORT)
    g = c.readline()
    check(b"STARTTLS" in g, "明文端口广告 STARTTLS")
    c.send("t4 STARTTLS")
    l = c.readline()
    check(b"t4 OK" in l, f"STARTTLS 被接受: {l!r}")
    c.starttls()
    c.send('t5 LOGIN "bridge" "s3cret"')
    check(b"t5 OK" in c.read_until_tag("t5")[-1], "STARTTLS 后 LOGIN 成功")
    c.send("t6 CAPABILITY")
    lines = c.read_until_tag("t6")
    check(b"STARTTLS" not in lines[0], "升级后不再广告 STARTTLS")
    c.close()

    # SMTP 隐式 TLS
    s = LineConn("127.0.0.1", SMTP_TLS_PORT, implicit_tls=True)
    check(s.readline().startswith(b"220"), "SMTP 465 隐式 TLS 问候正常")
    s.send("EHLO tls")
    lines = []
    while True:
        l = s.readline()
        lines.append(l)
        if l.startswith(b"250 "):
            break
    check(b"STARTTLS" not in b"\n".join(lines), "隐式 TLS 下不广告 STARTTLS")
    good = base64.b64encode(b"\x00bridge\x00s3cret").decode()
    s.send(f"AUTH PLAIN {good}")
    check(b"235" in s.readline(), "隐式 TLS 下 AUTH 成功")
    s.send("QUIT")
    s.readline()
    s.close()

    # SMTP 587 STARTTLS
    s = LineConn("127.0.0.1", SUBMISSION_PORT)
    check(s.readline().startswith(b"220"), "585/587 问候正常")
    s.send("EHLO tls")
    lines = []
    while True:
        l = s.readline()
        lines.append(l)
        if l.startswith(b"250 "):
            break
    check(b"STARTTLS" in b"\n".join(lines), "587 广告 STARTTLS")
    s.send("STARTTLS")
    check(b"220" in s.readline(), "587 STARTTLS 被接受")
    s.starttls()
    s.send("EHLO tls")
    lines = []
    while True:
        l = s.readline()
        lines.append(l)
        if l.startswith(b"250 "):
            break
    check(b"STARTTLS" not in b"\n".join(lines), "587 升级后不广告 STARTTLS")
    s.send(f"AUTH PLAIN {good}")
    check(b"235" in s.readline(), "587 升级后 AUTH 成功")
    s.send("QUIT")
    s.readline()
    s.close()


if __name__ == "__main__":
    if USE_TLS:
        test_tls()
    else:
        test_imap()
    print()
    if FAILED:
        print(f"失败 {len(FAILED)} 项:")
        for f in FAILED:
            print("  -", f)
        sys.exit(1)
    print("全部通过")
