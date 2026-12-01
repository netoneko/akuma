import sqlite3, json, os, sys, collections, re
name, w = sys.argv[1], sys.argv[2]
db = sqlite3.connect(os.path.expanduser("~/.local/share/goose/sessions/sessions.db"))
r = db.execute("select id,input_tokens,accumulated_input_tokens,accumulated_output_tokens,accumulated_cache_read_tokens from sessions where name=? order by created_at desc limit 1", (name,)).fetchone()
if not r: print("no session"); sys.exit()
sid = r[0]; tools = collections.Counter(); big = 0
for (cj,) in db.execute("select content_json from messages where session_id=?", (sid,)):
    try: c = json.loads(cj)
    except Exception: continue
    for p in c:
        if p.get("type") == "toolRequest":
            tools[p["toolCall"]["value"].get("name")] += 1
        if p.get("type") == "toolResponse": big = max(big, len(json.dumps(p.get("toolResult"))))
idx = os.path.join(w, "INDEX.md"); txt = open(idx).read() if os.path.exists(idx) else ""
names = ["boot", "console", "fdtable", "irq", "rng", "tty", "vfs"]
hit = sum(1 for n in names if n in txt.lower())
print(f"calls={sum(tools.values())} {dict(tools)} final_ctx={r[1]} in_total={r[2]} out={r[3]} cache_read={r[4]} biggest_result_chars={big}")
print(f"index_bytes={len(txt)} files_mentioned={hit}/7")
