# Usage: python quiz_render.py USERID [SkinName]
import sys, json, time, base64, hashlib, struct, subprocess, urllib.request
from pathlib import Path
from urllib.parse import urlencode

DANSER = Path(r"F:\danser-go")
SONGS = Path(r"D:\osu!\Songs")
SKINS = Path(r"D:\osu!\Skins")
COUNT = 10
UA = {"User-Agent": "osu-song-quiz"}

def fetch(url):
    with urllib.request.urlopen(urllib.request.Request(url, headers=UA), timeout=30) as r:
        return r.read()

KEY = (DANSER / "apikey.txt").read_text().strip()

def api(name, **q):
    return json.loads(fetch("https://osu.ppy.sh/api/%s?%s" % (name, urlencode(dict(q, k=KEY)))))

def text(s):
    b = s.encode()
    n, out = len(b), bytearray([11])
    while True:
        out.append(n & 127 | (128 if n > 127 else 0))
        n >>= 7
        if not n:
            return bytes(out) + b

def osr(md5, s, data):
    nums = [int(s[k]) for k in ("count300", "count100", "count50", "countgeki", "countkatu", "countmiss")]
    return (struct.pack("<bi", 0, 20250101) + text(md5) + text(s["username"]) + text(md5)
            + struct.pack("<6HiHBi", *nums, int(s["score"]), int(s["maxcombo"]), int(s["perfect"]), int(s["enabled_mods"]))
            + text("") + struct.pack("<qi", 638000000000000000, len(data)) + data
            + struct.pack("<q", int(s["score_id"])))

cfg = DANSER / "settings" / "default.json"
if cfg.exists():
    c = json.loads(cfg.read_text(encoding="utf-8"))
    c.setdefault("General", {}).update(OsuSongsDir=str(SONGS), OsuSkinsDir=str(SKINS))
    cfg.write_text(json.dumps(c, indent=4), encoding="utf-8")

uid = sys.argv[1]
done = 0
(DANSER / "replays_quiz").mkdir(exist_ok=True)
maps = json.loads(fetch("https://osu.ppy.sh/users/%s/beatmapsets/most_played?limit=100" % uid))
for m in maps:
    if done >= COUNT:
        break
    bid, sid = m["beatmap_id"], m["beatmapset"]["id"]
    if m["beatmap"]["mode"] != "osu":
        continue
    local = {hashlib.md5(f.read_bytes()).hexdigest(): f for d in SONGS.glob("%s *" % sid) for f in d.glob("*.osu")}
    if not local:
        continue
    try:
        md5 = api("get_beatmaps", b=bid)[0]["file_md5"]
        scores = api("get_scores", b=bid, u=uid, type="id", m=0, limit=1)
        if md5 not in local or not scores or scores[0]["replay_available"] != "1":
            continue
        s = scores[0]
        time.sleep(7)
        res = api("get_replay", b=bid, u=uid, type="id", m=0, mods=s["enabled_mods"])
        path = DANSER / "replays_quiz" / ("%s.osr" % bid)
        path.write_bytes(osr(md5, s, base64.b64decode(res["content"])))
        start = 0
        for line in local[md5].read_text(encoding="utf-8", errors="ignore").splitlines():
            if line.startswith("PreviewTime:"):
                start = max(0, int(line.split(":")[1]) // 1000)
        cmd = [str(DANSER / "danser-cli.exe"), "-replay", str(path), "-out", str(bid),
               "-start", str(start), "-end", str(start + 20), "-quickstart"]
        if len(sys.argv) > 2:
            cmd.append("-skin=" + sys.argv[2])
        subprocess.run(cmd, cwd=DANSER, check=True)
        done += 1
        print("Clip", done, m["beatmapset"]["title"])
    except Exception as e:
        print("skipped", bid, type(e).__name__)
print(done, "clips in", DANSER / "videos")
