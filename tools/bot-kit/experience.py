#!/usr/bin/env python3
"""Experience history and framework-improvement ledger (protocols/framework-improvement.md).

`experience/index.json` (schema 1) is the source of truth. `experience/HISTORY.md` and
`experience/ARCHIVE.md` are rendered from it deterministically; never edit them by hand.

  init-entry  Create experience/entries/<date>-<slug>.md from experience/TEMPLATE.md and
              register the session.
  import      Copy an entry (e.g. a bot repo's artifacts/experience-entry.md) into
              experience/entries/, register the session and record its tagged items.
  add-item    Add a new open friction/proposal item (EXP-NNN).
  bump        Record another occurrence of an open item.
  merge       Merge duplicate open items into one.
  resolve     Mark an item applied or wontfix.
  prune       Move resolved items to the archive and report merge candidates.
  list        List items.
  render      Re-render HISTORY.md and ARCHIVE.md.

`--framework-root` (default: the repo containing this file) selects the Bot Framework checkout,
so the tool also works from an installed bot repo. Zero dependencies, Python 3.9+.
Exit codes: 0 ok, 1 invalid input or index, 2 usage error.
"""
import argparse
import datetime
import json
import os
from pathlib import Path
import re
import subprocess
import sys

SCHEMA = 1
STATUSES = ('open', 'applied', 'wontfix')
RESOLVED = ('applied', 'wontfix')
ID_RE = re.compile(r'^EXP-(\d{3,})$')
DATE_RE = re.compile(r'^\d{4}-\d{2}-\d{2}$')
SLUG_RE = re.compile(r'^[a-z0-9][a-z0-9-]*$')
RECENT_SESSIONS = 20
ITEM_FIELDS = {
    'id': str, 'tag': str, 'count': int, 'summary': str, 'proposed_target': str,
    'status': str, 'first_seen': str, 'last_seen': str, 'seen_in': list, 'notes': list,
    'resolution_note': str,
}
SESSION_FIELDS = {
    'date': str, 'slug': str, 'bot': str, 'stack': str, 'mode': str, 'status': str,
    'summary': str, 'entry_path': (str, type(None)), 'item_ids': list,
}
HEADER = ('<!-- Managed by tools/bot-kit/experience.py from experience/index.json. Do not edit by hand; '
          'use the CLI, then `python tools/bot-kit/experience.py render`. -->')
META_KEYS = (('date', 'date'), ('bot', 'bot'), ('game', 'bot'), ('stack', 'stack'),
             ('platform', 'stack'), ('mode', 'mode'), ('kit', 'kit'), ('summary', 'summary'),
             ('slug', 'slug'))
META_RE = re.compile(r'^\s*[-*]\s*([A-Za-z][A-Za-z /_-]*?)\s*:\s*(.*?)\s*$')
BULLET_RE = re.compile(r'^\s*[-*]\s+\[([^\]]+)\]\s*(.*?)\s*$')
PLAIN_BULLET_RE = re.compile(r'^\s*[-*]\s+(.*?)\s*$')
UNTAGGED = 'general'
PAREN_RE = re.compile(r'\(\s*(target|status)\s*:\s*([^)]*?)\s*\)', re.IGNORECASE)
PLACEHOLDER_TAGS = {'area-tag', 'tag'}


class ExperienceError(Exception):
    """User-facing error: bad arguments, missing files or an invalid index."""


# ---------------------------------------------------------------- index storage

def empty_index():
    return {'schema': SCHEMA, 'next_item_id': 1, 'items': [], 'archived_items': [], 'sessions': []}


def exp_dir(root):
    d = Path(root) / 'experience'
    if not d.is_dir():
        raise ExperienceError(f'{d} not found; pass --framework-root <path-to-bot-framework>')
    return d


def id_number(item_id):
    m = ID_RE.match(item_id or '')
    return int(m.group(1)) if m else None


def validate_index(data):
    """Return a list of schema problems (empty when the index is valid)."""
    if not isinstance(data, dict):
        return ['index must be a JSON object']
    issues = []
    if data.get('schema') != SCHEMA:
        issues.append(f'schema: expected {SCHEMA}, got {data.get("schema")!r}')
    nxt = data.get('next_item_id')
    if not isinstance(nxt, int) or isinstance(nxt, bool) or nxt < 1:
        issues.append(f'next_item_id: expected integer >= 1, got {nxt!r}')
        nxt = None
    for key in ('items', 'archived_items', 'sessions'):
        if not isinstance(data.get(key), list):
            issues.append(f'{key}: expected a list')
    if issues:
        return issues
    seen_ids = set()
    for key in ('items', 'archived_items'):
        for i, item in enumerate(data[key]):
            where = f'{key}[{i}]'
            if not isinstance(item, dict):
                issues.append(f'{where}: expected an object')
                continue
            for field, typ in ITEM_FIELDS.items():
                if not isinstance(item.get(field), typ) or (typ is int and isinstance(item.get(field), bool)):
                    issues.append(f'{where}.{field}: missing or wrong type')
            num = id_number(item.get('id'))
            if num is None:
                issues.append(f'{where}.id: expected EXP-NNN, got {item.get("id")!r}')
            elif item['id'] in seen_ids:
                issues.append(f'{where}.id: duplicate {item["id"]}')
            else:
                seen_ids.add(item['id'])
                if nxt is not None and num >= nxt:
                    issues.append(f'{where}.id: {item["id"]} is not below next_item_id {nxt}')
            if item.get('status') not in STATUSES:
                issues.append(f'{where}.status: expected one of {STATUSES}, got {item.get("status")!r}')
            elif key == 'archived_items' and item['status'] == 'open':
                issues.append(f'{where}.status: archived items must be applied or wontfix')
            if isinstance(item.get('count'), int) and item['count'] < 1:
                issues.append(f'{where}.count: expected >= 1')
            if not isinstance(item.get('resolved_on'), (str, type(None))):
                issues.append(f'{where}.resolved_on: expected a date string or null')
    slugs = set()
    for i, sess in enumerate(data['sessions']):
        where = f'sessions[{i}]'
        if not isinstance(sess, dict):
            issues.append(f'{where}: expected an object')
            continue
        for field, typ in SESSION_FIELDS.items():
            if field not in sess or not isinstance(sess[field], typ):
                issues.append(f'{where}.{field}: missing or wrong type')
        if sess.get('slug') in slugs:
            issues.append(f'{where}.slug: duplicate {sess.get("slug")!r}')
        slugs.add(sess.get('slug'))
    return issues


def load_index(root):
    path = exp_dir(root) / 'index.json'
    if not path.is_file():
        return empty_index()
    try:
        data = json.loads(path.read_text(encoding='utf-8'))
    except ValueError as e:
        raise ExperienceError(f'{path}: invalid JSON: {e}') from e
    issues = validate_index(data)
    if issues:
        raise ExperienceError(f'{path}: invalid index: ' + '; '.join(issues))
    return data


def write_text(path, text):
    """Write UTF-8 with LF line endings atomically (repo is eol=lf)."""
    path = Path(path)
    tmp = path.with_name(path.name + '.tmp')
    with open(tmp, 'w', encoding='utf-8', newline='\n') as f:
        f.write(text)
    os.replace(tmp, path)


def save(root, data):
    issues = validate_index(data)
    if issues:
        raise ExperienceError('refusing to write invalid index: ' + '; '.join(issues))
    d = exp_dir(root)
    write_text(d / 'index.json', json.dumps(data, indent=2, ensure_ascii=False) + '\n')
    render_files(root, data)


# ---------------------------------------------------------------- rendering

def cell(value):
    text = ' '.join(str(value or '').split())
    return text.replace('|', '\\|') if text else '-'


def code_cell(value):
    return f'`{value}`' if value else '-'


def history_sort_key(item):
    return (-item['count'], _neg_date(item['last_seen']), id_number(item['id']))


def _neg_date(date):
    """Sort key that orders ISO dates descending."""
    return tuple(-int(p) for p in date.split('-')) if DATE_RE.match(date or '') else (0,)


def render_history(data):
    lines = [
        HEADER,
        '# Experience history',
        '',
        'Read this before changing the framework (`protocols/framework-improvement.md`). Rules: one item per '
        'distinct friction; `bump` a matching open item instead of adding a duplicate; `merge` duplicates '
        '(same tag or target); after the fix lands, `resolve` the item and `prune` it into `ARCHIVE.md`.',
        '',
        '## Active / Open Friction & Proposals',
        '',
    ]
    items = sorted(data['items'], key=history_sort_key)
    if items:
        lines += ['| ID | Count | Tag | Summary | Proposed target | Status | First seen | Last seen | Seen in |',
                  '| --- | ---: | --- | --- | --- | --- | --- | --- | --- |']
        for it in items:
            lines.append('| {} | {} | {} | {} | {} | {} | {} | {} | {} |'.format(
                it['id'], it['count'], cell(it['tag']), cell(it['summary']), code_cell(it['proposed_target']),
                it['status'], cell(it['first_seen']), cell(it['last_seen']), cell(', '.join(it['seen_in']))))
    else:
        lines.append('_None._')
    lines += ['', '## Recent Sessions', '']
    sessions = sorted(data['sessions'], key=lambda s: (_neg_date(s['date']), s['slug']))
    if sessions:
        lines += ['| Date | Session | Bot | Stack | Mode | Status | Items | Entry |',
                  '| --- | --- | --- | --- | --- | --- | --- | --- |']
        for s in sessions[:RECENT_SESSIONS]:
            lines.append('| {} | {} | {} | {} | {} | {} | {} | {} |'.format(
                cell(s['date']), cell(s['slug']), cell(s['bot']), cell(s['stack']), cell(s['mode']),
                cell(s['status']), cell(', '.join(s['item_ids'])), code_cell(s['entry_path'])))
        if len(sessions) > RECENT_SESSIONS:
            lines += ['', f'_{len(sessions) - RECENT_SESSIONS} older sessions are in `index.json`._']
    else:
        lines.append('_None._')
    return '\n'.join(lines) + '\n'


def render_archive(data):
    lines = [HEADER, '# Experience archive', '',
             'Resolved items moved out of `HISTORY.md` by `experience.py prune`.', '']
    items = sorted(data['archived_items'], key=lambda it: id_number(it['id']))
    if items:
        lines += ['| ID | Status | Tag | Count | Summary | Target | Resolved | Resolution |',
                  '| --- | --- | --- | ---: | --- | --- | --- | --- |']
        for it in items:
            lines.append('| {} | {} | {} | {} | {} | {} | {} | {} |'.format(
                it['id'], it['status'], cell(it['tag']), it['count'], cell(it['summary']),
                code_cell(it['proposed_target']), cell(it.get('resolved_on')), cell(it['resolution_note'])))
    else:
        lines.append('_None._')
    return '\n'.join(lines) + '\n'


def render_files(root, data):
    d = exp_dir(root)
    write_text(d / 'HISTORY.md', render_history(data))
    write_text(d / 'ARCHIVE.md', render_archive(data))


# ---------------------------------------------------------------- item helpers

def today():
    return datetime.date.today().isoformat()


def check_date(value):
    if value is None:
        return today()
    if not DATE_RE.match(value):
        raise ExperienceError(f'invalid date {value!r}; expected YYYY-MM-DD')
    try:
        datetime.date.fromisoformat(value)
    except ValueError as e:
        raise ExperienceError(f'invalid date {value!r}: {e}') from e
    return value


def check_slug(value):
    slug = slugify(value)
    if not slug:
        raise ExperienceError(f'invalid slug {value!r}')
    return slug


def slugify(value):
    return re.sub(r'-+', '-', re.sub(r'[^a-z0-9]+', '-', (value or '').lower())).strip('-')


def norm_tag(tag):
    t = '-'.join((tag or '').strip().lower().split())
    if not t:
        raise ExperienceError('tag must not be empty')
    return t


def norm_text(text):
    return ' '.join((text or '').lower().split())


def find_item(data, item_id, statuses=None):
    for it in data['items']:
        if it['id'] == item_id:
            if statuses and it['status'] not in statuses:
                raise ExperienceError(f'{item_id} is {it["status"]}; expected {"/".join(statuses)}')
            return it
    if any(it['id'] == item_id for it in data['archived_items']):
        raise ExperienceError(f'{item_id} is archived')
    raise ExperienceError(f'unknown item {item_id}')


def find_session(data, slug):
    return next((s for s in data['sessions'] if s['slug'] == slug), None)


def link_session(data, slug, item_id):
    sess = find_session(data, slug) if slug else None
    if sess is not None and item_id not in sess['item_ids']:
        sess['item_ids'].append(item_id)


def add_unique(seq, value):
    if value and value not in seq:
        seq.append(value)


def new_item(data, tag, summary, target='', session=None, note=None, date=None):
    if not (summary or '').strip():
        raise ExperienceError('summary must not be empty')
    date = check_date(date)
    item_id = f'EXP-{data["next_item_id"]:03d}'
    data['next_item_id'] += 1
    item = {
        'id': item_id, 'tag': norm_tag(tag), 'count': 1, 'summary': ' '.join(summary.split()),
        'proposed_target': (target or '').strip(), 'status': 'open', 'first_seen': date,
        'last_seen': date, 'seen_in': [], 'notes': [], 'resolution_note': '', 'resolved_on': None,
    }
    add_unique(item['seen_in'], session)
    add_unique(item['notes'], (note or '').strip())
    data['items'].append(item)
    link_session(data, session, item_id)
    return item


def bump_item(data, item_id, session=None, note=None, date=None):
    item = find_item(data, item_id, statuses=('open',))
    date = check_date(date)
    item['count'] += 1
    add_unique(item['seen_in'], session)
    add_unique(item['notes'], (note or '').strip())
    if date > item['last_seen']:
        item['last_seen'] = date
    if date < item['first_seen']:
        item['first_seen'] = date
    link_session(data, session, item_id)
    return item


def find_duplicate(data, tag, summary):
    """Open item with the same tag and the same normalized summary, if any."""
    for it in data['items']:
        if it['status'] == 'open' and it['tag'] == tag and norm_text(it['summary']) == norm_text(summary):
            return it
    return None


def record_item(data, tag, summary, target, session, date, note=None):
    """Bump an exact open duplicate or add a new item. Returns (item, 'added'|'bumped')."""
    tag = norm_tag(tag)
    dup = find_duplicate(data, tag, summary)
    if dup is not None:
        if target and not dup['proposed_target']:
            dup['proposed_target'] = target
        return bump_item(data, dup['id'], session=session, note=note, date=date), 'bumped'
    return new_item(data, tag, summary, target, session=session, note=note, date=date), 'added'


# ---------------------------------------------------------------- entry parsing

def is_placeholder(value):
    v = (value or '').strip()
    return (not v or v.lower() in ('...', '-', 'yyyy-mm-dd', 'none', 'n/a', 'na')
            or (v.startswith('<') and v.endswith('>')))


def parse_entry(text):
    """Parse metadata bullets and `- [tag] text (target: path)` bullets from an entry."""
    text = re.sub(r'<!--.*?-->', '', text, flags=re.DOTALL)
    meta, section, items = {}, None, []
    for line in text.splitlines():
        stripped = line.strip()
        if stripped.startswith('# ') and section is None:
            m = re.match(r'#\s+experience entry\s*:\s*(.+)$', stripped, re.IGNORECASE)
            if m and not is_placeholder(m.group(1)):
                meta.setdefault('slug', m.group(1).strip())
            continue
        if stripped.startswith('## '):
            heading = stripped[3:].lower()
            if 'friction' in heading or 'gap' in heading or 'failure' in heading:
                section = 'friction'
            elif 'proposed' in heading or 'improvement' in heading:
                section = 'proposal'
            else:
                section = 'other'
            continue
        if section is None:
            m = META_RE.match(line)
            if m and not is_placeholder(m.group(2)):
                key = m.group(1).strip().lower()
                for prefix, name in META_KEYS:
                    if key.startswith(prefix):
                        meta.setdefault(name, m.group(2).strip())
                        break
            continue
        if section in ('friction', 'proposal'):
            m = BULLET_RE.match(line)
            plain = None if m else PLAIN_BULLET_RE.match(line)
            if not m and not plain:
                continue
            tag, body = (m.group(1).strip(), m.group(2)) if m else (UNTAGGED, plain.group(1))
            fields = {k.lower(): v.strip().strip('`').strip() for k, v in PAREN_RE.findall(body)}
            summary = ' '.join(PAREN_RE.sub('', body).split()).rstrip(' .;,-')
            if tag.lower() in PLACEHOLDER_TAGS or is_placeholder(summary) or is_placeholder(tag):
                continue
            target = fields.get('target', '')
            items.append({'section': section, 'tag': tag, 'summary': summary,
                          'target': '' if is_placeholder(target) else target})
    return {'meta': meta, 'items': group_items(items)}


def group_items(raw):
    """One item per tag per entry: friction text is the summary, proposals add target + note."""
    grouped, by_tag = [], {}
    for it in sorted(raw, key=lambda r: 0 if r['section'] == 'friction' else 1):
        tag = norm_tag(it['tag'])
        cur = by_tag.get(tag) if tag != UNTAGGED else None
        if cur is None:
            cur = {'tag': tag, 'summary': it['summary'], 'target': it['target'], 'notes': []}
            by_tag[tag] = cur
            grouped.append(cur)
            continue
        if it['target'] and not cur['target']:
            cur['target'] = it['target']
        prefix = 'proposal: ' if it['section'] == 'proposal' else ''
        add_unique(cur['notes'], prefix + it['summary'])
    return grouped


# ---------------------------------------------------------------- commands

def kit_revision(root):
    try:
        proc = subprocess.run(['git', '-C', str(root), 'rev-parse', '--short', 'HEAD'],
                              capture_output=True, text=True, timeout=10, check=False)
    except (OSError, subprocess.SubprocessError):
        return 'unknown'
    return proc.stdout.strip() if proc.returncode == 0 and proc.stdout.strip() else 'unknown'


def new_session(data, root, date, slug, bot, stack, mode, status, summary, entry_rel):
    if find_session(data, slug) is not None:
        raise ExperienceError(f'session {slug!r} already exists; choose another --slug')
    sess = {'date': date, 'slug': slug, 'bot': bot or '', 'stack': stack or '', 'mode': mode or '',
            'status': status, 'summary': ' '.join((summary or '').split()), 'entry_path': entry_rel,
            'item_ids': []}
    data['sessions'].append(sess)
    return sess


def entry_target(root, date, slug):
    entries = exp_dir(root) / 'entries'
    entries.mkdir(exist_ok=True)
    dest = entries / f'{date}-{slug}.md'
    return dest, dest.relative_to(Path(root)).as_posix()


def fill_template(template, values):
    out, in_meta = [], True
    for line in template.splitlines():
        if line.strip().lower().startswith('# experience entry'):
            out.append(f'# Experience entry: {values["slug"]}')
            continue
        if line.startswith('## '):
            in_meta = False
        m = META_RE.match(line) if in_meta else None
        if m:
            key = m.group(1).strip().lower()
            name = next((n for p, n in META_KEYS if key.startswith(p)), None)
            if name in values and values[name]:
                out.append(f'- {m.group(1).strip()}: {values[name]}')
                continue
        out.append(line)
    return '\n'.join(out) + '\n'


def cmd_init_entry(args, root):
    data = load_index(root)
    date, slug = check_date(args.date), check_slug(args.slug)
    template = exp_dir(root) / 'TEMPLATE.md'
    if not template.is_file():
        raise ExperienceError(f'{template} not found')
    dest, rel = entry_target(root, date, slug)
    if dest.exists():
        raise ExperienceError(f'{rel} already exists')
    new_session(data, root, date, slug, args.bot, args.stack, args.mode, 'recorded', args.summary, rel)
    values = {'slug': slug, 'date': date, 'bot': args.bot, 'stack': args.stack, 'mode': args.mode,
              'kit': kit_revision(root), 'summary': args.summary}
    write_text(dest, fill_template(template.read_text(encoding='utf-8'), values))
    save(root, data)
    return {'session': slug, 'entry_path': rel}


def cmd_import(args, root):
    src = Path(args.entry_file)
    if not src.is_file():
        raise ExperienceError(f'{src} not found')
    if bool(args.tag) != bool(args.summary):
        raise ExperienceError('--tag and --summary must be given together')
    data = load_index(root)
    text = src.read_text(encoding='utf-8')
    parsed = parse_entry(text)
    meta = parsed['meta']
    date = check_date(args.date or meta.get('date'))
    slug = check_slug(args.slug or meta.get('slug') or '-'.join(
        x for x in (meta.get('bot'), meta.get('mode')) if x) or src.stem)
    if args.merge_into:
        find_item(data, args.merge_into, statuses=('open',))
    dest, rel = entry_target(root, date, slug)
    same_file = dest.exists() and dest.resolve() == src.resolve()
    if dest.exists() and not same_file:
        raise ExperienceError(f'{rel} already exists; pass another --slug or --date')
    new_session(data, root, date, slug, meta.get('bot'), meta.get('stack'), meta.get('mode'),
                'imported', meta.get('summary'), rel)
    candidates = list(parsed['items'])
    if args.tag:
        candidates.append({'tag': norm_tag(args.tag), 'summary': args.summary,
                           'target': args.target or '', 'notes': []})
    added, bumped = [], []
    if args.merge_into:
        notes = [f'[{c["tag"]}] {c["summary"]}' for c in candidates] or [None]
        for i, note in enumerate(notes):
            if i == 0:
                bump_item(data, args.merge_into, session=slug, note=note, date=date)
            else:
                add_unique(find_item(data, args.merge_into)['notes'], note)
        if args.target:
            find_item(data, args.merge_into)['proposed_target'] = args.target
        bumped.append(args.merge_into)
    else:
        for c in candidates:
            item, how = record_item(data, c['tag'], c['summary'], c['target'], slug, date)
            for note in c['notes']:
                add_unique(item['notes'], note)
            (added if how == 'added' else bumped).append(item['id'])
    if not same_file:
        write_text(dest, text if text.endswith('\n') else text + '\n')
    save(root, data)
    return {'session': slug, 'entry_path': rel, 'added': added, 'bumped': bumped}


def cmd_add_item(args, root):
    data = load_index(root)
    item = new_item(data, args.tag, args.summary, args.target, session=args.session,
                    note=args.note, date=args.date)
    save(root, data)
    return {'added': item['id']}


def cmd_bump(args, root):
    data = load_index(root)
    item = bump_item(data, args.id, session=args.session, note=args.note, date=args.date)
    save(root, data)
    return {'bumped': item['id'], 'count': item['count']}


def cmd_merge(args, root):
    data = load_index(root)
    drop_ids = list(dict.fromkeys(args.drop_ids))
    if args.keep_id in drop_ids:
        raise ExperienceError('keep-id must not also be a drop-id')
    keep = find_item(data, args.keep_id, statuses=('open',))
    drops = [find_item(data, d, statuses=('open',)) for d in drop_ids]
    for d in drops:
        keep['count'] += d['count']
        for s in d['seen_in']:
            add_unique(keep['seen_in'], s)
        add_unique(keep['notes'], f'merged {d["id"]}: {d["summary"]}')
        for n in d['notes']:
            add_unique(keep['notes'], n)
        keep['first_seen'] = min(keep['first_seen'], d['first_seen'])
        keep['last_seen'] = max(keep['last_seen'], d['last_seen'])
        if not keep['proposed_target'] and d['proposed_target']:
            keep['proposed_target'] = d['proposed_target']
    if args.summary:
        keep['summary'] = ' '.join(args.summary.split())
    if args.target:
        keep['proposed_target'] = args.target.strip()
    data['items'] = [it for it in data['items'] if it['id'] not in drop_ids]
    for sess in data['sessions']:
        if any(i in drop_ids for i in sess['item_ids']):
            ids = []
            for i in sess['item_ids']:
                add_unique(ids, keep['id'] if i in drop_ids else i)
            sess['item_ids'] = ids
    save(root, data)
    return {'kept': keep['id'], 'dropped': drop_ids, 'count': keep['count']}


def cmd_resolve(args, root):
    data = load_index(root)
    item = find_item(data, args.id)
    item['status'] = args.status
    item['resolution_note'] = ' '.join((args.note or '').split())
    item['resolved_on'] = check_date(args.date)
    save(root, data)
    return {'resolved': item['id'], 'status': item['status']}


def merge_candidates(items):
    groups = {}
    for it in items:
        if it['status'] != 'open':
            continue
        groups.setdefault(f'tag:{it["tag"]}', []).append(it['id'])
        if it['proposed_target']:
            groups.setdefault(f'target:{it["proposed_target"]}', []).append(it['id'])
    return [{'key': k, 'ids': v} for k, v in sorted(groups.items()) if len(v) > 1]


def cmd_prune(args, root):
    data = load_index(root)
    moved = [it for it in data['items'] if it['status'] in RESOLVED]
    data['items'] = [it for it in data['items'] if it['status'] not in RESOLVED]
    data['archived_items'].extend(moved)
    result = {'dry_run': args.dry_run, 'archived': [it['id'] for it in moved],
              'merge_candidates': merge_candidates(data['items']), 'deleted_entries': []}
    if args.delete_resolved_entries:
        resolved_ids = {it['id'] for it in data['archived_items'] if it['status'] in RESOLVED}
        entries = (exp_dir(root) / 'entries').resolve()
        for sess in data['sessions']:
            rel = sess['entry_path']
            if not rel or not sess['item_ids'] or not all(i in resolved_ids for i in sess['item_ids']):
                continue
            path = (Path(root) / rel).resolve()
            if path.parent != entries:
                raise ExperienceError(f'refusing to delete {rel}: not under experience/entries/')
            result['deleted_entries'].append(rel)
            if not args.dry_run:
                if path.exists():
                    path.unlink()
                sess['entry_path'] = None
                sess['status'] = 'pruned'
    if not args.dry_run:
        save(root, data)
    return result


def select_items(data, status, tag):
    rows = [(it, False) for it in data['items']] + [(it, True) for it in data['archived_items']]
    if status == 'archived':
        rows = [r for r in rows if r[1]]
    elif status != 'all':
        rows = [r for r in rows if r[0]['status'] == status]
    if tag:
        rows = [r for r in rows if r[0]['tag'] == norm_tag(tag)]
    return sorted(rows, key=lambda r: id_number(r[0]['id']))


def cmd_list(args, root):
    rows = select_items(load_index(root), args.status, args.tag)
    if args.json:
        print(json.dumps([dict(it, archived=arch) for it, arch in rows], indent=2, ensure_ascii=False))
        return None
    if not rows:
        print('No items.')
    for it, arch in rows:
        status = it['status'] + (' (archived)' if arch else '')
        target = f' -> {it["proposed_target"]}' if it['proposed_target'] else ''
        print(f'{it["id"]}  {status:<18} x{it["count"]:<3} [{it["tag"]}] {it["summary"]}{target}')
    return None


def cmd_render(args, root):
    data = load_index(root)
    render_files(root, data)
    return {'rendered': ['experience/HISTORY.md', 'experience/ARCHIVE.md']}


# ---------------------------------------------------------------- CLI

def build_parser():
    default_root = Path(__file__).resolve().parents[2]
    parser = argparse.ArgumentParser(description=__doc__.split('\n\n')[0])
    parser.add_argument('--framework-root', default=str(default_root),
                        help='Bot Framework checkout that holds experience/ (default: %(default)s).')
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument('--framework-root', default=argparse.SUPPRESS, help=argparse.SUPPRESS)
    sub = parser.add_subparsers(dest='command', required=True)

    p = sub.add_parser('init-entry', parents=[common], help='Create an entry from TEMPLATE.md.')
    p.add_argument('--slug', required=True)
    p.add_argument('--bot', required=True)
    p.add_argument('--stack', required=True)
    p.add_argument('--mode', required=True)
    p.add_argument('--date')
    p.add_argument('--summary', default='')
    p.set_defaults(func=cmd_init_entry)

    p = sub.add_parser('import', parents=[common], help='Import an entry file.')
    p.add_argument('entry_file')
    p.add_argument('--slug')
    p.add_argument('--date')
    p.add_argument('--merge-into', metavar='ID')
    p.add_argument('--tag')
    p.add_argument('--summary')
    p.add_argument('--target')
    p.set_defaults(func=cmd_import)

    p = sub.add_parser('add-item', parents=[common], help='Add an open item.')
    p.add_argument('--tag', required=True)
    p.add_argument('--summary', required=True)
    p.add_argument('--target', default='')
    p.add_argument('--session')
    p.add_argument('--note')
    p.add_argument('--date')
    p.set_defaults(func=cmd_add_item)

    p = sub.add_parser('bump', parents=[common], help='Record another occurrence of an open item.')
    p.add_argument('id')
    p.add_argument('--session')
    p.add_argument('--note')
    p.add_argument('--date')
    p.set_defaults(func=cmd_bump)

    p = sub.add_parser('merge', parents=[common], help='Merge open duplicates into keep-id.')
    p.add_argument('keep_id')
    p.add_argument('drop_ids', nargs='+')
    p.add_argument('--summary')
    p.add_argument('--target')
    p.set_defaults(func=cmd_merge)

    p = sub.add_parser('resolve', parents=[common], help='Mark an item applied or wontfix.')
    p.add_argument('id')
    p.add_argument('--status', required=True, choices=RESOLVED)
    p.add_argument('--note')
    p.add_argument('--date')
    p.set_defaults(func=cmd_resolve)

    p = sub.add_parser('prune', parents=[common], help='Archive resolved items; report merge candidates.')
    p.add_argument('--dry-run', action='store_true')
    p.add_argument('--delete-resolved-entries', action='store_true')
    p.set_defaults(func=cmd_prune)

    p = sub.add_parser('list', parents=[common], help='List items.')
    p.add_argument('--status', default='open', choices=STATUSES + ('archived', 'all'))
    p.add_argument('--tag')
    p.add_argument('--json', action='store_true')
    p.set_defaults(func=cmd_list)

    p = sub.add_parser('render', parents=[common], help='Re-render HISTORY.md and ARCHIVE.md.')
    p.set_defaults(func=cmd_render)
    return parser


def main(argv=None):
    args = build_parser().parse_args(argv)
    root = Path(args.framework_root).resolve()
    try:
        result = args.func(args, root)
    except ExperienceError as e:
        print(f'error: {e}', file=sys.stderr)
        return 1
    if result is not None:
        print(json.dumps(result, indent=2, ensure_ascii=False))
    return 0


if __name__ == '__main__':
    sys.exit(main())
