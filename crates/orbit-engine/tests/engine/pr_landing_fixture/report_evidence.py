import hashlib, json, os, sys
from pathlib import Path
mode, src, obs = sys.argv[1:]
if not Path('src/feature.txt').exists() and mode not in ('both', 'partial-both'): sys.exit(0)
if 'ORBIT_COMMAND_EVIDENCE_DIR' not in os.environ:
    Path(obs).write_text('unavailable-evidence-directory')
    sys.stdout.write(Path(src).read_text()); sys.exit(3)
d = Path(os.environ['ORBIT_COMMAND_EVIDENCE_DIR']); Path(obs).write_text(str(d))
raw = Path(src).read_bytes()
if mode == 'oversized': raw = b'x' * (1048576 + 1)
if mode == 'invalid-utf8': raw = b'\xff\xfe'
if mode == 'redacted': raw = b'Authorization: Bearer fixture-secret-token\n'
p = d / 'runner.log'; p.write_bytes(raw)
if mode == 'symlink': p.unlink(); p.symlink_to(src)
if mode == 'fifo': p.unlink(); os.mkfifo(p)
h = lambda b: hashlib.sha256(b).hexdigest()
e = dict(name='runner.log', source='logs/runner.log', bytes=len(raw),
    sha256=h(raw), complete=not mode.startswith('partial'))
m = dict(schema_version=1, invocation=os.environ['ORBIT_COMMAND_EVIDENCE_INVOCATION'], files=[e])
if mode == 'foreign': m['invocation'] = 'another-command'
if mode == 'outside': e['name'] = src
if mode == 'outside-source': e['source'] = '../runner.log'
if mode == 'digest': e['sha256'] = '0' * 64
if mode == 'size': e['bytes'] += 1
if mode == 'malformed': m['unexpected'] = True
if mode == 'malformed-secret': m['ghp_' + 'Q' * 34] = True
if mode == 'missing-complete': del e['complete']
if mode == 'total-oversized':
    raw = b'x' * 600000; p.write_bytes(raw); e.update(bytes=len(raw), sha256=h(raw))
    (d / 'another.log').write_bytes(raw); m['files'].append(dict(e, name='another.log'))
(d / 'manifest.json').write_text(json.dumps(m))
if mode == 'manifest-oversized': (d / 'manifest.json').write_text(' ' * (16384 + 1))
if mode == 'parent-swap':
    d.rename(d.with_name('anchored-renamed'))
    d.symlink_to(Path(src).parent, target_is_directory=True)
if mode == 'manifest-symlink': (d / 'manifest.json').unlink(); (d / 'manifest.json').symlink_to(src)
if mode == 'both' or mode.startswith(('partial-', 'secret-')): print('test broken ... FAILED')
else: sys.stdout.write(Path(src).read_text())
sys.exit(3)
