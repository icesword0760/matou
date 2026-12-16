import sys, subprocess, os
node, package, probe = sys.argv[1:]
command = ['/usr/bin/sandbox-exec','-p','(version 1)(allow default)(deny network*)(deny process-fork)(deny file-write*)',
           node,'--permission','--allow-fs-read='+package,'--allow-fs-read='+os.path.dirname(probe),probe,package]
import json, signal
signal.signal(signal.SIGALRM,lambda *_:sys.exit('timeout'))

def exercise(mode,proc):
    def log(expected):
        actual=proc.stderr.readline().strip()
        assert expected==actual,(expected,actual)
        return actual
    def send(**frame):
        proc.stdin.write(json.dumps(dict(jsonrpc='2.0',**frame))+'\n')
        proc.stdin.flush()
    sequence=[]
    changes=[]
    statuses=[]
    def read():
        line=proc.stdout.readline()
        assert line,'host stopped'
        f=json.loads(line)
        assert f['jsonrpc']=='2.0'
        if 'method' in f:
            assert f['params']['sessionId']=='R'
            sequence.append(f['method'])
        return f
    def rpc(method,params,error=None):
        i=len(sequence)+1
        send(id=i,method=method,params=params)
        while True:
            f=read()
            if 'method' not in f:break
            if f['method']=='session.event':changes.append(f['params']['event'])
            elif f['method']=='session.status':statuses.append(f['params']['status'])
            else:raise AssertionError(f)
        assert f['id']==i,f
        sequence.append(method+('!'+error if error else ''))
        if error:
            assert f['error']['code']==-32603 and error in f['error']['message'],f
        else:
            assert 'result' in f,f
            return f['result']
    def reverse(method):
        f=read()
        assert f['method']==method,f
        return f['id']
    def bypass(sid):
        for verb in ('prompt','query','working-directory/get','working-directory/set'):
            p=dict(sessionId=sid)
            if verb in ('prompt','query'):p['contentBlocks']=[dict(type='text',text='never')]
            if verb.endswith('set'):p['path']=os.getcwd()
            rpc('session/'+verb,p,'blocked')

    control=mode=='control'
    owner='sdk-jsonrpc-server' if control else 'local'
    print(mode,log('loader='+owner+' readers=1'),flush=True)
    target=dict(card='X',epoch=2,sessionId='R')
    rpc('initialize',dict(cwd=os.getcwd(),provider='P',model='A',approvalRequests=True,capabilities=dict(userQuestions=True)))
    if control:
        rpc('local/select',target,'unknown')
        print('  no patch: custom unknown')
    else:
        bypass('R')
        rpc('local/select',target,'blocked')
        if mode=='valid':
            assert rpc('session/resume',target)=={}
            q=reverse('user-question/ask')
            bypass('Z')
            for extra in (dict(epoch=1),dict(card='Y'),dict(sessionId='Z')):
                rpc('local/select',{**target,**extra},'blocked')
            assert rpc('local/select',target)['model']=='B'
            assert [(e['type'],e['data']['model']) for e in changes]==[('model/selection','B')]
            send(id=q,result=dict(answers=[dict(id='q',selected=['a'])]))
            send(id=reverse('approval/request'),result=dict(outcome='allowed-once'))
            print(' ',log('same-agent answer=a approval=allowed-once'))
            rpc('session/wait',dict(sessionId='R'))
            result=rpc('local/compact',target)
            assert result['text']=='No compactable history yet.'
            assert not any(e['type']=='user/message' for e in changes)
            rpc('session/prompt',dict(sessionId='R',contentBlocks=[dict(type='text',text='probe')]))
            assert rpc('local/steer',target)==1
            assert rpc('local/stop',target)==dict(status='idle',remaining=1)
            assert any(e['type']=='turn/end' and e['data']['reason']['kind']=='aborted' for e in changes)
            assert statuses==['running','idle']
            print('  compact=null route=B steer=queued stop=aborted idle retained=1')
        else:
            if mode=='card':target['card']='Y'
            if mode=='wrong-id':target['sessionId']='Z'
            if mode=='stale':target['epoch']=1
            error='card' if mode in ('card','wrong-id','stale') else dict(missing='missing',swap='post-open-mismatch').get(mode,'identity')
            rpc('session/resume',target,error)
            bypass('R')
            rpc('local/select',target,'blocked')
            assert not changes and not statuses
            print('  resume='+error+' prompt/query/cwd-get/cwd-set blocked before+after')
    assert rpc('shutdown',{})=={}
    if mode=='valid':
        print('  rejected frames='+str(sequence.count('local/select!blocked'))+' local, '+
              str(sum(f.startswith('session/') and f.endswith('!blocked') for f in sequence))+' SDK')
        print('  accepted frames:', ' > '.join(f for f in sequence if '!' not in f))
    opened=mode in ('valid','swap')
    trace='none' if control or mode in ('card','wrong-id','stale') else 'read' if mode=='missing' else 'read>read-close'
    if opened:trace+='>write>append>write-close'
    count=int(opened)
    summary=log(f'trace={trace} create=0 agents={count}/{count} readers=0')
    assert proc.wait(timeout=3)==0
    assert not proc.stderr.read()
    assert not proc.stdout.read()
    print(' ',summary,'shutdown=ack exit=0')

print('Node 24.13.0 DSH 0.2.2-rc.1 Cordis 4.1.0 Loader 1.1.0')
for mode in ('control','valid','child','directory','missing','card','wrong-id','stale','reused','swap'):
    signal.alarm(10)
    with subprocess.Popen(command+[mode],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
        try:exercise(mode,proc)
        finally:
            if proc.poll() is None:proc.kill()
    signal.alarm(0)
