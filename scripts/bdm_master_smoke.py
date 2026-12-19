"""Check local first import via real CLI processes; never accepts a user catalog."""
import hashlib, json, os, sqlite3, struct, subprocess, sys, tempfile, zlib
from pathlib import Path
from bdm_core_smoke import png, require, file_hash


def run(exe, root):
    library = root / 'library'
    library.mkdir()
    catalog = root / 'catalog.sqlite3'
    env = {k: v for k, v in os.environ.items() if k.upper() in {'PATH', 'SYSTEMROOT'}}
    env.update({k: str(root) for k in ('HOME','LOCALAPPDATA','TEMP','TMP','TMPDIR','USERPROFILE')})

    def call(op, data=None, expected=0):
        proc = subprocess.run([exe, op, '--project-root',root,'--catalog',catalog,
                               '--library-root',library,'--input','-','--allow-writes'],
                              input=json.dumps(data or {}).encode(), cwd=root, capture_output=True,
                              env=env, timeout=180)
        require(proc.returncode == expected, f'{op}: {proc.stdout[-400:]} {proc.stderr[-400:]}')
        return json.loads(proc.stdout)

    call('init')
    small = root / 'small.png'
    small.write_bytes(png())
    common = dict(reason='synthetic master receipt',model='offline')
    first = call('import_local',dict(**common,paths=[str(small)],collection='master_smoke'))
    collection = first['collection_id']
    w,h = 2304,2048
    def chunk(kind, data):
        return struct.pack('!I',len(data))+kind+data+struct.pack('!I',zlib.crc32(kind+data))
    # Deterministic patterned RGB fixture; no external/user data or credentials.
    # Compression level 1 is explicit: no generalization to real gallery savings.
    import random
    random_rows = random.Random(143).randbytes(3*w*32)
    rows = b''.join(b'\x00'+random_rows[i*3*w:(i+1)*3*w] for i in range(32))*(h//32)
    raw=b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('!IIBBBBB',w,h,8,2,0,0,0))+chunk(b'IDAT',zlib.compress(rows,1))+chunk(b'IEND',b'')
    src = root/'大图.png'
    src.write_bytes(raw)
    source_sha = file_hash(src)
    opts=dict(**common,paths=[str(src)],collection_id=collection,training_master_only=True)
    def apply():
        plan=call('import_local',dict(**opts,dry_run=True))
        require(plan['can_import'],'training plan unexpectedly blocked')
        return call('import_local',dict(**opts,expected_plan_sha256=plan['plan_sha256']))
    actual=apply()
    m=actual['items'][0]; r=m['training_master']
    require(r['source_sha256']==source_sha and r['master_sha256']==m['sha256'] and m['sha256']!=source_sha,'incorrect receipt')
    require(apply()['items'][0]['id']==m['id'],'duplicate forked')
    require(file_hash(src)==source_sha,'outside source modified')
    require(len(list((library/'originals').glob('*/original.jpg')))==1,'unexpected masters')
    target=next((library/'originals').glob('*/original.jpg'))
    require(file_hash(target)==m['sha256'],'published bytes differ')
    require(r['master_dimensions']==m['dimensions'] and 2048<m['dimensions'][0],'longest edge mistaken for area')
    denied=call('import_local',dict(**common,paths=[str(src)],collection_id=collection,dry_run=True))
    require(not denied['can_import'],'missing source archive counted as complete original')
    reopened=call('list',dict(collection_id=collection))
    require(any(x['id']==m['id'] and x['dimensions']==m['dimensions'] for x in reopened['images']),'reopen dimensions')
    require(len(list(target.parent.glob('downloaded-original.*')))==0,'unexpected archive')
    with sqlite3.connect(catalog) as db:
        require(db.execute('pragma quick_check').fetchone()[0]=='ok' and not db.execute('pragma foreign_key_check').fetchall(),'invalid catalog')
    def allocated(path):
        value=getattr(path.stat(),'st_blocks',None)
        return None if value is None else value*512
    return dict(source_bytes=len(raw),master_bytes=target.stat().st_size,source_allocated=allocated(src),master_allocated=allocated(target),source_sha256=source_sha,master_sha256=m['sha256'],dimensions=m['dimensions'],reference='hypothetical full-size managed copy; external source untouched',quality=r['jpeg_quality'])


if __name__=='__main__':
    with tempfile.TemporaryDirectory(prefix='BDM-master-smoke-') as tmp:
        print(json.dumps(run(Path(sys.argv[1]).resolve(strict=True),Path(tmp).resolve()),ensure_ascii=False))
