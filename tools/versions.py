#!/usr/bin/env -S uv run --quiet --script
# /// script
# requires-python = ">=3.10"
# dependencies = ["pyyaml>=6"]
# ///
"""versions.yaml → git tags (and, through the release workflow, GitHub releases).

versions.yaml maps each version to the commit it is and its release notes:

    0.1.0:
      ref: 3f2c9a1b7d4e     # a commit hash or tag; or "main" = the commit you're on now
      notes: first release

A "main" entry releases the current tree: Cargo.toml (and Cargo.lock) get that version, everything is
flattened into one commit, that commit is tagged, and the entry is pinned to its hash in a follow-up
amend (a commit can't contain its own hash). At most one entry can say "main".

    versions.py plan                    what apply would do (read-only)
    versions.py apply [--push] [--prune]
        --push   also force-push main and the changed tags (the release workflow follows)
        --prune  also delete v* tags that aren't in versions.yaml (on GitHub too with --push)
"""
import os, re, subprocess, sys

import yaml

sys.stdout.reconfigure(line_buffering=True)   # keep our lines in order with the git/make output we interleave

FILE = 'versions.yaml'
REMOTE = os.environ.get('REMOTE', 'origin')
MSG = os.environ.get('MSG') or 'sonicast'
TAGS = os.path.join(os.path.dirname(os.path.abspath(__file__)), 'tags.sh')
SEMVER = re.compile(r'^v?(\d+)\.(\d+)\.(\d+)$')


def die(msg):
    sys.exit(f'versions: {msg}')


def run(*cmd, check=True, quiet=False):
    r = subprocess.run(cmd, capture_output=True, text=True)
    if check and r.returncode:
        die(f"{' '.join(cmd)} failed:\n{r.stderr.strip() or r.stdout.strip()}")
    return r.stdout.strip() if r.returncode == 0 else None


def show(*cmd):   # run with output passed through
    if subprocess.run(cmd).returncode:
        die(f"{' '.join(cmd)} failed")


def git(*a, check=True):
    return run('git', *a, check=check)


def key(v):
    return tuple(int(x) for x in SEMVER.match(v).groups())


def load():
    if not os.path.exists(FILE):
        return {}
    with open(FILE) as f:
        data = yaml.safe_load(f) or {}
    if not isinstance(data, dict):
        die(f'{FILE}: expected "version: {{ref, notes}}" entries')
    out = {}
    for k, e in data.items():
        v = str(k)
        if not SEMVER.match(v):
            die(f'{FILE}: "{k}" isn\'t a version like 1.2.3 (quote it if YAML read it as a number)')
        v = v.lstrip('v')
        if not isinstance(e, dict) or not str(e.get('ref') or '').strip() or not str(e.get('notes') or '').strip():
            die(f'{FILE}: {v} needs both "ref:" and "notes:"')
        if v in out:
            die(f'{FILE}: {v} is listed twice')
        out[v] = {'ref': str(e['ref']).strip(), 'notes': str(e['notes']).strip()}
    mains = [v for v, e in out.items() if e['ref'] == 'main']
    if len(mains) > 1:
        die(f'{FILE}: only one version can be "ref: main" (have {", ".join(mains)})')
    return out


def resolve(ref):
    if ref == 'main':
        return git('rev-parse', 'HEAD')
    c = git('rev-parse', '-q', '--verify', f'{ref}^{{commit}}', check=False)
    if not c:   # released snapshots are only reachable through their tags: fetch them once
        git('fetch', '-q', REMOTE, '--tags', check=False)
        c = git('rev-parse', '-q', '--verify', f'{ref}^{{commit}}', check=False)
    return c or die(f'unknown ref "{ref}" (not a commit or tag here or on {REMOTE})')


def local_tags():
    out = {}
    for line in (git('for-each-ref', 'refs/tags/v*', '--format=%(refname:short) %(objectname) %(*objectname)') or '').splitlines():
        t, obj, peeled = (line.split() + [''])[:3]
        out[t] = {'obj': obj, 'commit': peeled or obj, 'notes': (git('tag', '-l', '--format=%(contents)', t) or '').strip()}
    return out


def remote_tags():
    objs, peel = {}, {}
    for line in (git('ls-remote', '--tags', REMOTE, check=False) or '').splitlines():
        h, ref = line.split()
        t = ref.removeprefix('refs/tags/')
        if t.endswith('^{}'):
            peel[t[:-3]] = h
        else:
            objs[t] = h
    return {t: {'obj': o, 'commit': peel.get(t, o)} for t, o in objs.items() if t.startswith('v')}


def fetch_missing(rem):
    """Copy GitHub's tags that don't exist locally (a fresh clone, or after untag). Never touches local tags,
    so comparisons see the real tag objects instead of planning to recreate (and re-release) them."""
    missing = [t for t in rem if not git('rev-parse', '-q', '--verify', f'refs/tags/{t}', check=False)]
    if missing:
        git('fetch', '-q', '--no-tags', REMOTE, *[f'refs/tags/{t}:refs/tags/{t}' for t in missing])
        print(f'fetched from {REMOTE}: {" ".join(missing)}')


def cargo_version(commit=None):
    text = git('show', f'{commit}:Cargo.toml', check=False) if commit else open('Cargo.toml').read()
    m = re.search(r'^version = "(.*)"', text or '', re.M)
    return m.group(1) if m else None


def short(h):
    return h[:7] if h else '-'


def plan(entries, loc, rem):
    rows = []
    for v in sorted(entries, key=key):
        e, t = entries[v], f'v{v}'
        cur = loc.get(t)
        if e['ref'] == 'main':
            want = git('rev-parse', 'HEAD')
            dirty = bool(git('status', '--porcelain'))
            if cur and cur['commit'] == want and cur['notes'] == e['notes'] and not dirty and cargo_version() == v:
                act = 'ok (pin to this commit)'
            else:
                act = f'{"re-release" if cur else "release"} current tree' + (f'; Cargo.toml {cargo_version()} → {v}' if cargo_version() != v else '')
            rows.append((v, 'main', short(want) + '+', short(cur and cur['commit']), act, rem.get(t)))
            continue
        want = resolve(e['ref'])
        if not cur:
            act = 'create'
        elif cur['commit'] != want:
            act = f'move {short(cur["commit"])} → {short(want)}'
        elif cur['notes'] != e['notes']:
            act = 'update notes'
        else:
            act = 'ok'
        cv = cargo_version(want)
        if cv != v:
            act += f'  ⚠ Cargo.toml there says {cv}: the release build will fail'
        rows.append((v, e['ref'], short(want), short(cur and cur['commit']), act, rem.get(t)))
    extra = sorted((set(loc) | set(rem)) - {f'v{v}' for v in entries}, key=lambda t: key(t) if SEMVER.match(t) else (0,))
    return rows, extra


def cmd_plan():
    entries, rem = load(), remote_tags()
    fetch_missing(rem)
    loc = local_tags()
    rows, extra = plan(entries, loc, rem)
    if not rows and not extra:
        print(f'no versions yet: add one to {FILE}, e.g.\n\n  0.1.0:\n    ref: main\n    notes: first release\n')
        return
    print(f'{"VERSION":<9} {"REF":<14} {"COMMIT":<9} {"TAG NOW":<9} {"GITHUB":<9} ACTION')
    for v, ref, want, cur, act, r in rows:
        t = loc.get(f'v{v}')
        gh = 'in sync' if r and t and r['obj'] == t['obj'] and act.startswith('ok') else ('push' if r or t or not act.startswith('ok') else '-')
        print(f'{v:<9} {ref[:14]:<14} {want:<9} {cur:<9} {gh:<9} {act}')
    for t in extra:
        where = ' + '.join(w for w, d in (('local', loc), ('GitHub', rem)) if t in d)
        print(f'{t.lstrip("v"):<9} {"-":<14} {short((loc.get(t) or rem.get(t))["commit"]):<9} {"":<9} {"":<9} not in {FILE} ({where}): kept; PRUNE=1 deletes')
    print('\n+ = the commit that will be made from the current tree. make apply-versions (local) / make push-versions (publish)')


def pin(v, commit):
    """Rewrite `ref: main` → `ref: <hash>` under version v, keeping the file's formatting and comments."""
    lines, out, inside, done = open(FILE).read().split('\n'), [], False, False
    head = re.compile(rf'^["\']?v?{re.escape(v)}["\']?\s*:')
    for line in lines:
        if not done:
            if head.match(line):
                inside = True
                new = re.sub(r'(\bref\s*:\s*)["\']?main["\']?', rf'\g<1>{commit[:12]}', line, count=1)   # flow style {ref: main, ...}
                done = new != line
                line = new
            elif inside and line and not line[0].isspace():
                inside = False
            elif inside:
                new = re.sub(r'^(\s+ref\s*:\s*)["\']?main["\']?', rf'\g<1>{commit[:12]}', line, count=1)
                done = new != line
                line = new
        out.append(line)
    if not done:
        die(f'could not find "ref: main" under {v} in {FILE} to pin it to {commit[:12]}')
    open(FILE, 'w').write('\n'.join(out))


def flatten_commit():
    root = git('rev-list', '--max-parents=0', 'HEAD').split()[0]
    git('reset', '-q', '--soft', root)
    git('add', '-A')
    git('commit', '-q', '--amend', '-m', MSG)


def cmd_apply(push, prune):
    entries = load()
    fetch_missing(remote_tags())
    main_v = next((v for v, e in entries.items() if e['ref'] == 'main'), None)
    if main_v:
        e = entries[main_v]
        if cargo_version() != main_v:
            text = open('Cargo.toml').read()
            open('Cargo.toml', 'w').write(re.sub(r'^version = ".*"', f'version = "{main_v}"', text, count=1, flags=re.M))
            print(f'Cargo.toml → {main_v}')
        show('make', '-s', '--no-print-directory', 'lock')
        flatten_commit()
        show(TAGS, 'tag', main_v, 'HEAD', e['notes'])
        released = git('rev-parse', 'HEAD')
        pin(main_v, released)
        git('add', FILE)
        git('commit', '-q', '--amend', '-m', MSG)
        print(f'{FILE}: {main_v} pinned to {released[:12]} (main is now {short(git("rev-parse", "HEAD"))}, the same tree plus this pin)')
    for v in sorted(entries, key=key):
        if v != main_v:
            show(TAGS, 'tag', v, resolve(entries[v]['ref']), entries[v]['notes'])
    loc, rem = local_tags(), remote_tags()
    extra = sorted((set(loc) | set(rem)) - {f'v{v}' for v in entries})
    if prune:
        for t in extra:
            if t in loc:
                git('tag', '-d', t)
                print(f'{t} deleted locally (not in {FILE})')
    elif extra:
        print(f'not in {FILE}, kept: {" ".join(extra)} (PRUNE=1 deletes them)')
    if not push:
        print('local only: make push-versions to publish')
        return
    show('make', '-s', '--no-print-directory', 'git-force-push')
    for v in sorted(entries, key=key):
        show(TAGS, 'push', v)
    if prune:
        for t in extra:
            if t in rem:
                show(TAGS, 'push-untag', t)


if __name__ == '__main__':
    a = sys.argv[1:]
    if a[:1] == ['plan']:
        cmd_plan()
    elif a[:1] == ['apply']:
        cmd_apply('--push' in a, '--prune' in a)
    else:
        sys.exit(__doc__)
