#!/usr/bin/env python3
"""cloud-mail-smtp 端到端联调脚本（需要先启动 dev/cm_mock.py 与 cloud-mail-smtp）。

登录语义：
  用户名 = cloud-mail 账号邮箱（密码 = cloud-mail 密码）
    - `admin@example.com`   多邮箱：INBOX/Sent 聚合 + 每个邮箱一个文件夹
    - `admin@example.com*`  单邮箱：只暴露该邮箱的 INBOX/Sent
"""
import base64
import json
import re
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

USER = "admin@example.com"
PASSWORD = "secret"

FAILED = []


def check(cond, msg):
    if cond:
        print(f"  ok  - {msg}")
    else:
        print(f" FAIL - {msg}")
        FAILED.append(msg)


class LineConn:
    """带行缓冲的文本协议连接，支持 STARTTLS 升级。"""

    def __init__(self, host, port, implicit_tls=False):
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
        lines = []
        while True:
            line = self.readline(timeout)
            while line.endswith(b"}") and b"{" in line:
                n = int(line[line.rfind(b"{") + 1 : -1].decode())
                data = self.read_exact(n)
                lines.append(line + b"\r\n" + data)
                line = self.readline(timeout)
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


def imap_login(user=USER, password=PASSWORD, tag="a1", port=IMAP_PORT):
    c = LineConn("127.0.0.1", port)
    c.readline()
    c.send(f'{tag} LOGIN "{user}" "{password}"')
    lines = c.read_until_tag(tag)
    ok = lines[-1].startswith(tag.encode() + b" OK")
    return c, ok, b"\n".join(lines)


def select(c, tag, mailbox):
    c.send(f'{tag} SELECT "{mailbox}"')
    lines = c.read_until_tag(tag)
    return b"\n".join(lines)


def exists_count(select_text):
    for line in select_text.split(b"\n"):
        if line.startswith(b"* ") and line.endswith(b" EXISTS"):
            return int(line.split()[1])
    return -1


# ---------------- 多邮箱模式 ----------------

def test_imap_multi():
    print("== IMAP 多邮箱模式（文件夹） ==")
    c, ok, _ = imap_login()
    check(ok, "透传登录 admin@example.com 成功")
    c.send("a2 CAPABILITY")
    lines = c.read_until_tag("a2")
    check(any(b"IMAP4rev1" in l for l in lines), "CAPABILITY 含 IMAP4rev1")

    # LIST：INBOX/Sent 聚合 + 每个邮箱一个文件夹
    c.send('a3 LIST "" "*"')
    lines = c.read_until_tag("a3")
    joined = b"\n".join(lines)
    for name in [
        b'"INBOX"',
        b'"Sent"',
        b'"admin@example.com"',
        b'"Sent:admin@example.com"',
        b'"alias@example.com"',
        b'"Sent:alias@example.com"',
    ]:
        check(name in joined, f"LIST 含文件夹 {name.decode()}")
    check(b'(\\HasNoChildren) "/" "admin@example.com"' in joined, "邮箱文件夹带 \\HasNoChildren")
    check(b'(\\HasNoChildren) "/" "INBOX"' in joined, "INBOX 带 \\HasNoChildren")

    # 各文件夹的邮件数
    s = select(c, "a4", "INBOX")
    check(exists_count(s) == 3, f"INBOX（聚合）3 封: {exists_count(s)}")
    check(b"READ-WRITE" in s and b"UIDVALIDITY 1" in s, "SELECT 返回 UIDVALIDITY / READ-WRITE")

    check(exists_count(select(c, "a5", "admin@example.com")) == 2, "admin@example.com 有 2 封")
    check(exists_count(select(c, "a6", "Sent:admin@example.com")) == 1, "Sent:admin@example.com 有 1 封")
    c.send("a6b UID FETCH 3 (FLAGS)")
    check(
        b"\\Seen" in b"\n".join(c.read_until_tag("a6b")),
        "已发送邮件（cloud-mail 里 unread 默认 0）在 IMAP 中视为 \\Seen",
    )
    check(exists_count(select(c, "a7", "alias@example.com")) == 1, "alias@example.com 有 1 封")
    check(exists_count(select(c, "a8", "Sent:alias@example.com")) == 0, "Sent:alias@example.com 为 0 封")
    c.send('a9 SELECT "nope@example.com"')
    check(b"a9 NO" in c.read_until_tag("a9")[-1], "不存在的文件夹返回 NO")

    # 摘要（full=0）快照被 ENVELOPE 渲染后，不能污染头/BODYSTRUCTURE/大小缓存：
    # 否则之后补齐的完整记录仍会拿到 text/plain 的残缺渲染，客户端 header 与 body 不一致。
    select(c, "a9a", "INBOX")
    c.send("a9b UID FETCH 1 (ENVELOPE)")
    check(b"ENVELOPE (" in b"\n".join(c.read_until_tag("a9b")), "摘要快照可取 ENVELOPE")
    c.send("a9c UID FETCH 1 (RFC822.HEADER BODYSTRUCTURE RFC822.SIZE)")
    raw9c = b"\n".join(c.read_until_tag("a9c"))
    check(
        b'boundary="=_cm_1_alt"' in raw9c,
        f"完整记录的 RFC822.HEADER 仍为 multipart/alternative: {raw9c[:120]!r}",
    )
    check(b'"HTML"' in raw9c, "完整记录的 BODYSTRUCTURE 仍含 text/html 分区")
    m = re.search(rb"RFC822\.SIZE (\d+)", raw9c)
    declared = int(m.group(1)) if m else -1
    c.send("a9d UID FETCH 1 BODY.PEEK[]")
    raw9d = b"\n".join(c.read_until_tag("a9d"))
    m2 = re.search(rb"BODY\[\] \{(\d+)\}", raw9d)
    actual = int(m2.group(1)) if m2 else -2
    check(
        declared == actual and declared > 100,
        f"RFC822.SIZE 与实际 BODY[] 一致: {declared} vs {actual}",
    )

    # 回到聚合 INBOX，做标准 IMAP 操作
    select(c, "a10", "INBOX")
    c.send("a11 UID FETCH 1:* (FLAGS UID RFC822.SIZE ENVELOPE BODYSTRUCTURE)")
    lines = c.read_until_tag("a11")
    joined = b"\n".join(lines)
    check(b"UID 1" in joined and b"UID 2" in joined and b"UID 4" in joined, "聚合 INBOX 含 UID 1,2,4")
    check(b"ENVELOPE (" in joined and b"BODYSTRUCTURE" in joined, "含 ENVELOPE / BODYSTRUCTURE")

    c.send("a12 UID FETCH 1 (BODY[])")
    joined = b"\n".join(c.read_until_tag("a12"))
    check(b"hi there" in joined, "BODY[] 含正文")

    c.send("a13 UID FETCH 2 (BODY.PEEK[])")
    joined = b"\n".join(c.read_until_tag("a13"))
    check(b"report.txt" in joined and b"cmVwb3J0IGJvZHkK" in joined, "附件 BODY[] 正常")

    # 数字 section（客户端常只抓正文分片）
    c.send("a13a UID FETCH 2 (BODY.PEEK[1.1])")
    joined = b"\n".join(c.read_until_tag("a13a"))
    check(b"BODY[1.1]" in joined and b"see attached" in joined, "BODY[1.1] 取到 text/plain 正文")
    c.send("a13b UID FETCH 2 (BODY.PEEK[2.MIME])")
    joined = b"\n".join(c.read_until_tag("a13b"))
    check(b"Content-Disposition: attachment" in joined, "BODY[2.MIME] 取到附件 MIME 头")
    c.send("a13c UID FETCH 1 (BODY.PEEK[1])")
    joined = b"\n".join(c.read_until_tag("a13c"))
    check(b"hi there" in joined, "非 multipart 消息的 BODY[1] 即正文")

    c.send("a14 UID FETCH 2 (BODY.PEEK[HEADER.FIELDS (SUBJECT FROM)]<0.1000>)")
    joined = b"\n".join(c.read_until_tag("a14"))
    check(b"Subject: Report attached" in joined and b"Date:" not in joined, "HEADER.FIELDS 过滤正常")

    c.send('a15 UID SEARCH SUBJECT "Hello"')
    check(c.read_until_tag("a15")[0] == b"* SEARCH 1", "UID SEARCH SUBJECT 命中 1")

    c.send("a16 UID SEARCH UNSEEN")
    check(c.read_until_tag("a16")[0] == b"* SEARCH 2 4", "UID SEARCH UNSEEN 命中 2 4")

    # 标记已读 / 星标
    c.send("a17 UID STORE 2 +FLAGS (\\Seen)")
    check(b"\\Seen" in b"\n".join(c.read_until_tag("a17")), "STORE +FLAGS \\Seen")
    st = mock_state()
    check({e["emailId"]: e for e in st["emails"]}[2]["unread"] == 1, "已读写回 cloud-mail")

    c.send("a18 UID STORE 2 +FLAGS (\\Flagged)")
    check(b"\\Flagged" in b"\n".join(c.read_until_tag("a18")), "STORE +FLAGS \\Flagged")
    check(2 in mock_state()["stars"], "星标写回 cloud-mail")

    c.send("a19 UID FETCH 2 (FLAGS)")
    joined = b"\n".join(c.read_until_tag("a19"))
    check(b"\\Seen" in joined and b"\\Flagged" in joined, "FLAGS 含 \\Seen \\Flagged")

    # cloud-mail 不具备的能力：标记未读 / \Answered 直接回 NO
    c.send("a19a UID STORE 2 -FLAGS (\\Seen)")
    check(b"a19a NO" in c.read_until_tag("a19a")[-1], "清除 \\Seen 被拒绝")
    c.send("a19b UID STORE 2 +FLAGS (\\Answered)")
    check(b"a19b NO" in c.read_until_tag("a19b")[-1], "\\Answered 被拒绝")
    c.send("a19c UID FETCH 2 (FLAGS)")
    joined = b"\n".join(c.read_until_tag("a19c"))
    check(
        b"\\Seen" in joined and b"\\Flagged" in joined and b"\\Answered" not in joined,
        "被拒绝的 STORE 未改变 FLAGS",
    )

    # 删除 + EXPUNGE（删除别名邮箱的邮件 4，验证跨文件夹同步）
    c.send("a20 UID STORE 4 +FLAGS (\\Deleted)")
    check(b"\\Deleted" in b"\n".join(c.read_until_tag("a20")), "标记 \\Deleted")
    c.send("a21 UID EXPUNGE 4")
    joined = b"\n".join(c.read_until_tag("a21"))
    check(b"EXPUNGE" in joined, "UID EXPUNGE 返回 EXPUNGE")
    st = mock_state()
    check(any(4 in r for r in st["deleted"]), "删除已调用 cloud-mail")
    check(exists_count(select(c, "a22", "alias@example.com")) == 0, "别名文件夹同步移除该邮件")

    c.send("a23 STATUS INBOX (MESSAGES UNSEEN UIDNEXT UIDVALIDITY)")
    joined = b"\n".join(c.read_until_tag("a23"))
    check(b"MESSAGES 2" in joined and b"UIDNEXT 3" in joined, f"STATUS 正确: {joined[-70:]!r}")

    # Geary 风格：UID FETCH 未显式请求 UID 时，响应必须隐含返回 UID（RFC 3501 §6.4.8）
    select(c, "a23pre", "INBOX")
    c.send("a23a UID FETCH 1:2 (ENVELOPE)")
    joined = b"\n".join(c.read_until_tag("a23a"))
    check(
        b"UID 1" in joined and b"UID 2" in joined and b"ENVELOPE (" in joined,
        f"UID FETCH 响应隐含 UID: {joined[:120]!r}",
    )
    c.send("a23b UID FETCH 1 BODY.PEEK[1]<0.256>")
    joined = b"\n".join(c.read_until_tag("a23b"))
    check(b"UID 1" in joined and b"BODY[1]<0>" in joined, "UID FETCH body 片段也带 UID")

    # Geary 风格 UID SEARCH：`UID SEARCH UID <range>`
    c.send("a23c UID SEARCH UID 1:*")
    check(c.read_until_tag("a23c")[0] == b"* SEARCH 1 2", "UID SEARCH UID 1:* 命中 1 2")
    c.send("a23d UID SEARCH UID 2:*")
    check(c.read_until_tag("a23d")[0] == b"* SEARCH 2", "UID SEARCH UID 2:* 命中 2")

    # 省略括号的 STATUS（少数客户端）与回显客户端给的邮箱名大小写
    c.send('a23e STATUS "inbox" MESSAGES UNSEEN')
    joined = b"\n".join(c.read_until_tag("a23e"))
    check(
        joined.startswith(b'* STATUS "inbox" (MESSAGES 2 UNSEEN 0)'),
        f"省略括号的 STATUS 正常: {joined[:80]!r}",
    )

    c.send('a24 CREATE "Drafts"')
    check(b"a24 NO" in c.read_until_tag("a24")[-1], "CREATE 被拒绝")
    c.send("a25 APPEND INBOX")
    check(b"a25 NO" in c.read_until_tag("a25")[-1], "APPEND 被拒绝")

    # 非法登录
    for tag, user, password, desc in [
        ("b1", USER, "wrong", "密码错误"),
        ("b2", "admin", PASSWORD, "用户名不是邮箱"),
        ("b3", "admin@example.com**", PASSWORD, "多个 * 后缀"),
        ("b4", "nobody@example.com", PASSWORD, "账号不存在"),
        ("b5", "extra@example.com*", PASSWORD, "单邮箱模式下邮箱不属于该账号"),
    ]:
        c2 = LineConn("127.0.0.1", IMAP_PORT)
        c2.readline()
        c2.send(f'{tag} LOGIN "{user}" "{password}"')
        last = c2.read_until_tag(tag)[-1]
        check(b" NO " in last, f"{desc} → 拒绝 ({last[:60]!r})")
        c2.close()

    check(select(c, "a26", "INBOX") != b"", "会话仍可用")
    c.close()


# ---------------- 单邮箱模式 / SMTP ----------------

def test_single_and_smtp():
    print("== IMAP 单邮箱模式（邮箱*） ==")
    c, ok, _ = imap_login(user="admin@example.com*", tag="s1")
    check(ok, "登录 admin@example.com* 成功")

    c.send('s2 LIST "" "*"')
    joined = b"\n".join(c.read_until_tag("s2"))
    check(joined.count(b"* LIST") == 2, f"单邮箱模式只有 2 个文件夹: {joined!r}")
    check(b'"INBOX"' in joined and b'"Sent"' in joined, "只有 INBOX 与 Sent")
    check(b'"alias@example.com"' not in joined, "不暴露其他邮箱文件夹")

    s = select(c, "s3", "INBOX")
    check(exists_count(s) == 2, f"单邮箱 INBOX 仅 2 封（不含别名邮箱）: {exists_count(s)}")
    check(exists_count(select(c, "s4", "Sent")) >= 1, "单邮箱 Sent 可读")
    c.send("s5 STATUS INBOX (MESSAGES UNSEEN)")
    joined = b"\n".join(c.read_until_tag("s5"))
    check(b"MESSAGES 2" in joined, f"STATUS INBOX: {joined[-50:]!r}")
    c.close()

    print("== SMTP ==")
    c = LineConn("127.0.0.1", SMTP_PORT)
    check(c.readline().startswith(b"220"), "SMTP 问候 220")
    c.send("EHLO test.local")
    lines = []
    while True:
        l = c.readline()
        lines.append(l)
        if l.startswith(b"250 "):
            break
    joined = b"\n".join(lines)
    check(b"AUTH PLAIN LOGIN" in joined, "EHLO 广告 AUTH PLAIN LOGIN")

    c.send("MAIL FROM:<admin@example.com>")
    check(b"530" in c.readline(), "未认证 MAIL 返回 530")

    bad = base64.b64encode(b"\x00admin@example.com\x00wrong").decode()
    c.send(f"AUTH PLAIN {bad}")
    check(c.readline().startswith(b"535"), "错误密码返回 535")

    bad_user = base64.b64encode(b"\x00admin\x00secret").decode()
    c.send(f"AUTH PLAIN {bad_user}")
    check(c.readline().startswith(b"535"), "用户名格式错误返回 535")

    good = base64.b64encode(b"\x00admin@example.com\x00secret").decode()
    c.send(f"AUTH PLAIN {good}")
    check(c.readline().startswith(b"235"), "AUTH PLAIN 成功")

    c.send("MAIL FROM:<admin@example.com>")
    check(c.readline().startswith(b"250"), "MAIL FROM 成功")
    c.send("RCPT TO:<bob@ext.com>")
    check(c.readline().startswith(b"250"), "RCPT TO bob 成功")
    c.send("RCPT TO:<cc@ext.com>")
    check(c.readline().startswith(b"250"), "RCPT TO cc 成功")
    c.send("RCPT TO:<secret@ext.com>")
    check(c.readline().startswith(b"250"), "RCPT TO secret 成功")
    c.send("DATA")
    check(c.readline().startswith(b"354"), "DATA 返回 354")

    body = """From: Admin <admin@example.com>\r
To: Bob <bob@ext.com>\r
Cc: cc@ext.com\r
Subject: =?UTF-8?B?5rWL6K+VIFNNVFAg5Y+R5L+h?=\r
In-Reply-To: <msg1@ext.com>\r
MIME-Version: 1.0\r
Content-Type: multipart/mixed; boundary="BOUND"\r
\r
--BOUND\r
Content-Type: text/plain; charset=utf-8\r
\r
hello smtp 你好\r
..dotline\r
--BOUND\r
Content-Type: text/html; charset=utf-8\r
\r
<b>hello smtp 你好</b>\r
--BOUND\r
Content-Type: text/plain; name="att.txt"\r
Content-Disposition: attachment; filename="att.txt"\r
Content-Transfer-Encoding: base64\r
\r
aGVsbG8gYXR0YWNobWVudA==\r
--BOUND--\r
.\r
""".encode("utf-8")
    c.send_raw(body)
    resp = c.readline()
    check(resp.startswith(b"250"), f"DATA 提交成功: {resp!r}")

    # 非本人 From → 回退到第一个账号
    c.send("RSET")
    c.readline()
    c.send("MAIL FROM:<nobody@other.com>")
    check(c.readline().startswith(b"250"), "非本人 From 被接受（回退）")
    c.send("RCPT TO:<dave@ext.com>")
    c.readline()
    c.send("DATA")
    c.readline()
    c.send_raw(b"From: nobody@other.com\r\nTo: dave@ext.com\r\nSubject: fallback\r\n\r\nfallback body\r\n.\r\n")
    check(c.readline().startswith(b"250"), "回退发信成功")

    c.send("QUIT")
    check(c.readline().startswith(b"221"), "QUIT 返回 221")
    c.close()

    st = mock_state()
    sent = st["sent"]
    last2 = sent[-2:]
    first, second = last2[0], last2[1]
    check(first["accountId"] == 1, f"accountId=1: {first.get('accountId')}")
    check(first["receiveEmail"] == ["bob@ext.com"], f"receiveEmail: {first.get('receiveEmail')}")
    check(first["ccEmail"] == ["cc@ext.com"], f"ccEmail: {first.get('ccEmail')}")
    check(first["bccEmail"] == ["secret@ext.com"], f"bccEmail: {first.get('bccEmail')}")
    check(first["subject"] == "测试 SMTP 发信", f"subject 解码: {first.get('subject')!r}")
    check("hello smtp 你好" in first["text"], f"text 提取: {first.get('text')!r}")
    check("\n.dotline" in first["text"], "dot-stuffing 还原")
    check("<b>hello smtp 你好</b>" in first["content"], "content 提取 HTML")
    check(first["sendType"] == "reply" and first.get("emailId") == 1, "回复语义")
    check(len(first["attachments"]) == 1 and first["attachments"][0]["filename"] == "att.txt", "附件解析")
    check(first["attachments"][0]["content"] == "aGVsbG8gYXR0YWNobWVudA==", "附件 base64 内容")
    check(second["accountId"] == 1 and second["receiveEmail"] == ["dave@ext.com"], "回退发信使用第一个账号")

    # AUTH LOGIN 机制
    c = LineConn("127.0.0.1", SMTP_PORT)
    c.readline()
    c.send("EHLO login-test")
    while True:
        if c.readline().startswith(b"250 "):
            break
    c.send("AUTH LOGIN")
    check(c.readline().startswith(b"334"), "AUTH LOGIN 挑战 1")
    c.send(base64.b64encode(b"admin@example.com").decode())
    check(c.readline().startswith(b"334"), "AUTH LOGIN 挑战 2")
    c.send(base64.b64encode(b"secret").decode())
    check(c.readline().startswith(b"235"), "AUTH LOGIN 成功")
    c.send("QUIT")
    c.readline()
    c.close()

    # 多邮箱模式：From 用别名邮箱 → 使用对应账号（accountId 2）
    c, ok, _ = imap_login()
    check(ok, "多邮箱会话登录")
    m = LineConn("127.0.0.1", SMTP_PORT)
    m.readline()
    m.send("EHLO multi-test")
    while True:
        if m.readline().startswith(b"250 "):
            break
    m.send(f"AUTH PLAIN {good}")
    check(m.readline().startswith(b"235"), "多邮箱 AUTH 成功")
    m.send("MAIL FROM:<alias@example.com>")
    m.readline()
    m.send("RCPT TO:<eve@ext.com>")
    m.readline()
    m.send("DATA")
    m.readline()
    m.send_raw(b"From: alias@example.com\r\nTo: eve@ext.com\r\nSubject: from alias\r\n\r\nalias send\r\n.\r\n")
    check(m.readline().startswith(b"250"), "别名邮箱发信成功")
    m.send("QUIT")
    m.readline()
    m.close()
    st = mock_state()
    check(st["sent"][-1]["accountId"] == 2, f"别名邮箱发送使用 accountId=2: {st['sent'][-1].get('accountId')}")

    # 单邮箱模式：From 用别名邮箱 → 强制使用该单邮箱账号（accountId 1）
    c.close()
    s, ok, _ = imap_login(user="admin@example.com*", tag="s6")
    check(ok, "单邮箱会话登录")
    m = LineConn("127.0.0.1", SMTP_PORT)
    m.readline()
    m.send("EHLO single-test")
    while True:
        if m.readline().startswith(b"250 "):
            break
    good_single = base64.b64encode(b"\x00admin@example.com*\x00secret").decode()
    m.send(f"AUTH PLAIN {good_single}")
    check(m.readline().startswith(b"235"), "单邮箱 AUTH 成功")
    m.send("MAIL FROM:<alias@example.com>")
    m.readline()
    m.send("RCPT TO:<frank@ext.com>")
    m.readline()
    m.send("DATA")
    m.readline()
    m.send_raw(b"From: alias@example.com\r\nTo: frank@ext.com\r\nSubject: single mode\r\n\r\nsingle body\r\n.\r\n")
    check(m.readline().startswith(b"250"), "单邮箱模式发信成功")
    m.send("QUIT")
    m.readline()
    m.close()
    st = mock_state()
    check(st["sent"][-1]["accountId"] == 1, f"单邮箱模式强制使用该邮箱账号: {st['sent'][-1].get('accountId')}")
    s.close()


# ---------------- IDLE ----------------

def test_idle():
    print("== IMAP IDLE ==")
    c, ok, _ = imap_login(tag="a1")
    check(ok, "IDLE 连接登录")
    select(c, "a4", "INBOX")

    other, ok, _ = imap_login(tag="o1")
    check(ok, "第二连接登录")
    select(other, "o2", "INBOX")

    c.send("a5 IDLE")
    check(c.readline().startswith(b"+ idling"), "IDLE 得到 + idling")
    other.send("o3 UID STORE 1 +FLAGS (\\Flagged)")
    other.read_until_tag("o3")
    got = c.readline(timeout=10)
    check(b"FETCH" in got and b"\\Flagged" in got and b"UID 1" in got, f"IDLE 收到标志变化: {got!r}")
    c.send("DONE")
    check(b"a5 OK" in c.read_until_tag("a5")[-1], "IDLE 以 DONE 结束")

    # 发信后 Sent 收到 EXISTS
    select(c, "a6", "Sent")
    c.send("a7 IDLE")
    check(c.readline().startswith(b"+ idling"), "Sent 上 IDLE 正常")

    m = LineConn("127.0.0.1", SMTP_PORT)
    m.readline()
    m.send("EHLO idle-test")
    while True:
        if m.readline().startswith(b"250 "):
            break
    good = base64.b64encode(b"\x00admin@example.com\x00secret").decode()
    m.send(f"AUTH PLAIN {good}")
    m.readline()
    m.send("MAIL FROM:<admin@example.com>")
    m.readline()
    m.send("RCPT TO:<grace@ext.com>")
    m.readline()
    m.send("DATA")
    m.readline()
    m.send_raw(b"From: admin@example.com\r\nTo: grace@ext.com\r\nSubject: idle push\r\n\r\nx\r\n.\r\n")
    check(m.readline().startswith(b"250"), "IDLE 触发用发信成功")
    m.send("QUIT")
    m.readline()
    m.close()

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
    check(seen_new, "发信后 Sent 收到 EXISTS 推送")
    c.send("DONE")
    check(b"a7 OK" in c.read_until_tag("a7")[-1], "IDLE 结束")
    c.send("a8 LOGOUT")
    lines = c.read_until_tag("a8")
    check(any(b"BYE" in l for l in lines), "LOGOUT 返回 BYE")
    c.close()
    other.close()


def test_poll_latest():
    print("== 轮询增量（/email/latest，无 count 扫描） ==")
    c, ok, _ = imap_login(tag="p1")
    check(ok, "增量轮询：登录")
    st = select(c, "p2", "INBOX")
    before = exists_count(st)
    req = urllib.request.Request(
        MOCK + "/__push",
        data=json.dumps({"subject": "poll latest"}).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req) as r:
        r.read()
    got = None
    deadline = time.time() + 25
    while time.time() < deadline:
        n = exists_count(select(c, "p3", "INBOX"))
        if n == before + 1:
            got = n
            break
        time.sleep(1)
    check(got == before + 1, f"增量轮询发现新收件（{before} → {got}）")
    c.send("p9 LOGOUT")
    c.read_until_tag("p9")
    c.close()


def test_sync_on_demand():
    print("== 客户端同步（SELECT/STATUS/NOOP 立即拉取最新） ==")
    c, ok, _ = imap_login(tag="s1")
    check(ok, "主动同步：登录")
    before = exists_count(select(c, "s2", "INBOX"))
    time.sleep(5.3)  # 越过 5 秒节流窗口
    req = urllib.request.Request(
        MOCK + "/__push",
        data=json.dumps({"subject": "sync on demand"}).encode(),
        headers={"Content-Type": "application/json"},
        method="POST",
    )
    with urllib.request.urlopen(req) as r:
        r.read()
    c.send("s3 NOOP")
    lines = c.read_until_tag("s3")
    check(b"s3 OK" in lines[-1], "NOOP 正常返回")
    # 不等轮询周期，同步命令后立刻 SELECT 应已包含新邮件
    after = exists_count(select(c, "s4", "INBOX"))
    check(after == before + 1, f"同步命令后立即看到新邮件（{before} → {after}）")
    c.send("s9 LOGOUT")
    c.read_until_tag("s9")
    c.close()


def test_tls():
    print("== TLS / STARTTLS ==")
    c = LineConn("127.0.0.1", IMAP_TLS_PORT, implicit_tls=True)
    g = c.readline()
    check(g.startswith(b"* OK") and b"STARTTLS" not in g, "IMAP 隐式 TLS 正常")
    c.send(f't1 LOGIN "{USER}" "{PASSWORD}"')
    check(b"t1 OK" in c.read_until_tag("t1")[-1], "TLS 下 LOGIN 成功")
    check(exists_count(select(c, "t2", "INBOX")) == 3, "TLS 下 SELECT 成功")
    c.send("t3 LOGOUT")
    c.read_until_tag("t3")
    c.close()

    c = LineConn("127.0.0.1", IMAP_PORT)
    g = c.readline()
    check(b"STARTTLS" in g, "明文端口广告 STARTTLS")
    c.send("t4 STARTTLS")
    check(b"t4 OK" in c.readline(), "STARTTLS 被接受")
    c.starttls()
    c.send(f't5 LOGIN "{USER}" "{PASSWORD}"')
    check(b"t5 OK" in c.read_until_tag("t5")[-1], "STARTTLS 后 LOGIN 成功")
    c.send("t6 CAPABILITY")
    check(b"STARTTLS" not in c.read_until_tag("t6")[0], "升级后不再广告 STARTTLS")
    c.close()

    s = LineConn("127.0.0.1", SMTP_TLS_PORT, implicit_tls=True)
    check(s.readline().startswith(b"220"), "SMTP 隐式 TLS 问候正常")
    s.send("EHLO tls")
    lines = []
    while True:
        l = s.readline()
        lines.append(l)
        if l.startswith(b"250 "):
            break
    check(b"STARTTLS" not in b"\n".join(lines), "隐式 TLS 下不广告 STARTTLS")
    good = base64.b64encode(b"\x00admin@example.com\x00secret").decode()
    s.send(f"AUTH PLAIN {good}")
    check(b"235" in s.readline(), "隐式 TLS 下 AUTH 成功")
    s.send("QUIT")
    s.readline()
    s.close()

    s = LineConn("127.0.0.1", SUBMISSION_PORT)
    check(s.readline().startswith(b"220"), "提交端口问候正常")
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
    while True:
        if s.readline().startswith(b"250 "):
            break
    s.send(f"AUTH PLAIN {good}")
    check(b"235" in s.readline(), "587 升级后 AUTH 成功")
    s.send("QUIT")
    s.readline()
    s.close()


if __name__ == "__main__":
    if USE_TLS:
        test_tls()
    else:
        test_imap_multi()
        test_single_and_smtp()
        test_idle()
        test_poll_latest()
        test_sync_on_demand()
    print()
    if FAILED:
        print(f"失败 {len(FAILED)} 项:")
        for f in FAILED:
            print("  -", f)
        sys.exit(1)
    print("全部通过")
