#!/usr/bin/env python3
"""用 Python 标准库 imaplib / smtplib 模拟真实客户端行为，做兼容性冒烟测试。"""
import imaplib
import json
import smtplib
import ssl
import sys
import urllib.request
from email.message import EmailMessage

IMAP_PORT = 1143      # 明文 + STARTTLS
IMAP_TLS_PORT = 1993  # 隐式 TLS
SMTP_PORT = 1587      # 提交端口 + STARTTLS

USER = "admin@example.com"
PASSWORD = "secret"

ctx = ssl.create_default_context()
ctx.check_hostname = False
ctx.verify_mode = ssl.CERT_NONE

fails = []


def check(cond, msg):
    print(("  ok  - " if cond else " FAIL - ") + msg)
    if not cond:
        fails.append(msg)


print("== imaplib（多邮箱模式）==")
m = imaplib.IMAP4("127.0.0.1", IMAP_PORT)
m.starttls(ctx)
typ, _ = m.login(USER, PASSWORD)
check(typ == "OK", "imaplib login 成功")
typ, data = m.list()
names = b" ".join(data)
check(typ == "OK" and b'"INBOX"' in names and b'"Sent"' in names, "LIST 含 INBOX/Sent")
check(b'"admin@example.com"' in names and b'"admin@example.com/Sent"' in names, "LIST 含每个邮箱的文件夹")
typ, data = m.select("INBOX")
check(typ == "OK" and data[0] == b"3", f"select INBOX 3 封: {data}")
typ, data = m.select('"admin@example.com"')
check(typ == "OK" and data[0] == b"2", f"select 邮箱文件夹 2 封: {data}")
typ, data = m.select("INBOX")
typ, data = m.status("INBOX", "(MESSAGES UNSEEN UIDNEXT)")
check(typ == "OK", f"imaplib status: {data}")
typ, data = m.uid("SEARCH", None, "ALL")
check(typ == "OK" and b"1" in data[0], f"imaplib UID SEARCH ALL: {data}")
typ, data = m.uid("FETCH", "1:*", "(FLAGS UID RFC822.SIZE ENVELOPE)")
check(typ == "OK" and len(data) >= 1, "imaplib UID FETCH 元数据成功")
typ, data = m.uid("FETCH", "1", "(BODY.PEEK[])")
check(typ == "OK" and b"hi there" in data[0][1], "imaplib UID FETCH 正文成功")
typ, data = m.uid("FETCH", "1", "(BODY.PEEK[HEADER.FIELDS (SUBJECT FROM)])")
check(typ == "OK" and b"Subject:" in data[0][1], "imaplib 取指定头成功")
typ, data = m.uid("FETCH", "1", "(BODY[TEXT]<0.50>)")
check(typ == "OK", "imaplib 部分读取成功")
typ, data = m.uid("STORE", "1", "+FLAGS", "(\\Deleted)")
check(typ == "OK", "imaplib STORE +FLAGS 成功")
typ, data = m.uid("EXPUNGE", "1")
check(typ == "OK", "imaplib UID EXPUNGE 成功")
m.logout()

print("== imaplib（单邮箱模式 admin@example.com*）==")
m = imaplib.IMAP4_SSL("127.0.0.1", IMAP_TLS_PORT, ssl_context=ctx)
typ, _ = m.login(USER + "*", PASSWORD)
check(typ == "OK", "IMAP_SSL 单邮箱登录成功")
typ, data = m.list()
names = b" ".join(data)
check(len(data) == 2 and b'"INBOX"' in names and b'"Sent"' in names, f"单邮箱只有 2 个文件夹: {data}")
typ, data = m.select("INBOX")
check(typ == "OK" and data[0] == b"1", f"单邮箱 INBOX 1 封（前面删了 1 封）: {data}")
m.logout()

print("== smtplib 发信 ==")
msg = EmailMessage()
msg["From"] = "Admin <admin@example.com>"
msg["To"] = "Bob <bob@ext.com>"
msg["Subject"] = "stdlib 发信测试"
msg.set_content("这是纯文本正文 stdlib")
msg.add_alternative("<p>这是 HTML 正文 stdlib</p>", subtype="html")
msg.add_attachment(b"hello stdlib attachment", maintype="application", subtype="octet-stream", filename="s.bin")

s = smtplib.SMTP("127.0.0.1", SMTP_PORT, timeout=15)
s.starttls(context=ctx)
code, resp = s.login(USER, PASSWORD)
check(code == 235, f"smtplib login: {code} {resp}")
s.send_message(msg)
check(True, "smtplib send_message 成功")
s.quit()

state = json.loads(urllib.request.urlopen("http://127.0.0.1:8899/__state").read())
last = state["sent"][-1]
check(last["subject"] == "stdlib 发信测试", f"主题: {last['subject']}")
check("这是纯文本正文 stdlib" in last["text"], "纯文本正文")
check("<p>这是 HTML 正文 stdlib</p>" in last["content"], "HTML 正文")
check(len(last["attachments"]) == 1 and last["attachments"][0]["filename"] == "s.bin", "附件")
check(last["attachments"][0]["contentType"] == "application/octet-stream", "附件类型")
check(last["receiveEmail"] == ["bob@ext.com"], "收件人")
check(last["accountId"] == 1, "发件账号")

print()
if fails:
    print("失败:")
    for f in fails:
        print(" -", f)
    sys.exit(1)
print("全部通过")
