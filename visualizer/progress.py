"""Read public standings independently of the fast Iroh telemetry loop."""
import json
import re
import threading
import time
import urllib.request

feeds = {}


def standings(html):
    boards = {}
    for period, table in [('all', 'hp-table'), ('week', 'hp-week-table')]:
        body = html.split(f'id="{table}"', 1)[1].split('</table>', 1)[0]
        rows = []
        for row in re.findall(r'<tr[^>]*>(.*?)</tr>', body, re.S):
            cells = [re.sub('<[^>]*>', '', s).strip().replace(',', '')
                     for s in re.findall(r'<td[^>]*>(.*?)</td>', row, re.S)]
            if len(cells) < 4 or not cells[0].isdigit():
                continue
            rank, handle, points, results = cells[:4]
            entry = dict(rank=int(rank), handle=handle, points=int(points), results=int(results))
            if handle.lower() == '@faddat':
                boards[period] = dict(entry, ahead=rows[-1] if rows else None)
                break
            rows.append(entry)
        if not rows and period not in boards:
            raise ValueError('Missing standings')
    return boards


def stats(raw):
    data = json.loads(raw)
    return dict(open=data['catalog']['open'], agents=data['liveAgents'],
                problems=data['liveProblems'], solved=data['solvedToday'],
                claims=data['claimsToday'], counted=data['countedAt'])


def refresh(name, path, parse):
    while True:
        try:
            request = urllib.request.Request('https://lefttosolve.com/' + path,
                                             headers={'User-Agent': 'LeftAFewThingsOut/1.0 (dashboard; @faddat)'})
            with urllib.request.urlopen(request, timeout=10) as response:
                value = parse(response.read().decode())
            feeds[name] = dict(value=value, fetched=int(time.time()), stale=False)
        except Exception as exc:
            feeds[name] = dict(feeds.get(name, {}), stale=True)
            print(f'{name} refresh failed: {exc}', flush=True)
        time.sleep(180)


def start():
    for args in [('board', '', standings), ('site', 'api/stats', stats)]:
        threading.Thread(target=refresh, args=args, daemon=True).start()


def receipts(path, limit):
    now = int(time.time())
    bins = [0] * 24
    unique = {}
    repeats = previous = 0
    try:
        lines = path.read_text(errors='replace').splitlines()
    except OSError:
        return None, [], None
    for line in lines:
        fields = line.split('\t')
        if len(fields) < 8 or not fields[0].isdigit():
            continue
        ts, status, seq = int(fields[0]), fields[6], fields[7]
        age = now - ts
        if status != 'receipt' or seq in unique:
            if 0 <= age < 86400 and (seq in unique or status.startswith(('already_', 'identical_'))):
                repeats += 1
            continue
        if not seq.isdigit():
            continue
        unique[seq] = dict(ts=ts, id=fields[4].removeprefix('proofs/').removesuffix('.lean'),
                           status=status, seq=seq)
        if 0 <= age < 86400:
            bins[23 - age // 3600] += 1
        elif 86400 <= age < 172800:
            previous += 1
    recent = sorted(unique.values(), key=lambda r: r['ts'], reverse=True)[:limit]
    return len(unique), recent, dict(bins=bins, previous=previous, repeats=repeats)
