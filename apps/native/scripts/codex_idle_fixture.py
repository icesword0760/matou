"""Stock CLI, synthetic thread only. Never send input until the idle title and history match."""
import fcntl
import json
import os
import pty
import re
import select
import struct
import subprocess
import termios
import time


def resume(cmd, env, cwd, thread, model, hits, titles, prompt, previous):
    before = len(hits)
    prior_titles = len(titles)
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 40, 140, 0, 0))
    out = bytearray()

    def read(seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end and proc.poll() is None:
            if select.select([master], [], [], .1)[0]:
                chunk = os.read(master, 65536)
                out.extend(chunk)
                if b'\x1b[6n' in chunk:
                    os.write(master, b'\x1b[1;1R')

    try:
        with subprocess.Popen(cmd, cwd=cwd, env=dict(env, TERM='xterm-256color',LANG='en_US.UTF-8'),
                              stdin=slave, stdout=slave, stderr=slave) as proc:
            try:
                read(4)
                frames = re.findall(rb'\x1b\][02];([^\x07\x1b]+)', out)
                prefix, actual = frames[-1].decode().split(' | ')
                prefix = prefix.removesuffix('...')
                sessions = list((cwd.parent / 'home/cdx/sessions').rglob(f'*{prefix}*.jsonl'))
                assert len(sessions) == 1 and sessions[0].name.endswith(thread+'.jsonl')
                with sessions[0].open() as f:
                    meta = json.loads(f.readline())['payload']
                    events = [json.loads(line) for line in f]
                latest = [r['payload'] for r in events if r['payload'].get('type')=='thread_settings_applied'][-1]
                assert latest['thread_id'] == thread
                settings = latest['thread_settings']
                assert 'model_provider="'+meta['model_provider']+'"' in cmd
                assert settings['model_provider_id']==meta['model_provider'] and settings['model']==model
                usage = [r['payload'] for r in events if r['payload'].get('type')=='token_count'][-1]
                assert usage['info']['last_token_usage']['total_tokens'] > 0
                assert b"v0.169.1)" in out
                print('idle' , actual, 'prefix',len(prefix), 'id', meta['id']==thread,
                      'provider', meta.get('model_provider'), 'version',meta.get('cli_version'),
                      'history',previous.encode() in out, 'requests',len(hits)-before,flush=True)
                assert meta['cwd']==str(cwd) and meta['id']==thread and meta['cli_version']=='0.169.1'
                assert actual==model and thread.startswith(prefix) and len(prefix)==29
                assert previous.encode() in out and b'Ask Codex' in out and proc.poll() is None
                assert len(hits)==before and len(titles)==prior_titles
                if prompt:
                    os.write(master,prompt.encode())
                    read(.5)
                    assert len(hits)==before and len(titles)==prior_titles
                    os.write(master,b'\r')
                    read(4)
                    print('first',hits[before:],flush=True)
                    assert len(hits)==before+1
                    if len(titles)>prior_titles:
                        index = cwd.parent/'home/cdx/session_index.jsonl'
                        assert index.is_file() and "Fixture title" in index.read_text()
                else:
                    assert len(hits)==before and len(titles)==prior_titles
            finally:
                if proc.poll() is None:
                    proc.kill()
    finally:
        os.close(master)
        os.close(slave)
