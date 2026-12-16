import sys, subprocess, os
node, package, probe = sys.argv[1:]
command = ['/usr/bin/sandbox-exec','-p','(version 1)(allow default)(deny network*)(deny process-fork)(deny file-write*)',
           node,'--permission','--allow-fs-read='+package,'--allow-fs-read='+probe,probe,package]
import json, signal
signal.signal(signal.SIGALRM,lambda *_:sys.exit('timeout'))
def exercise(mode,proc):
    def check_log(expected):
        line=proc.stderr.readline().strip()
        assert line==expected,line
        print(line)
    print(mode,'epoch',epoch)
    check_log('ready activation=ready readers=1')
    def send(**frame):
        proc.stdin.write(json.dumps(dict(jsonrpc='2.0',**frame))+'\n')
        proc.stdin.flush()
    pending=[]
    changes=[]
    def read():
        line=proc.stdout.readline()
        assert line,'host stopped'
        f=json.loads(line)
        assert f['jsonrpc']=='2.0'
        if 'method' in f:
            if f['method']=='session.event':changes.append(f['params']['event'])
            else:pending.append(f)
        return f
    def rpc(i,method,params,error=None):
        send(id=i,method=method,params=params)
        while True:
            f=read()
            if 'method' not in f:break
        assert f['id']==i,f
        if error:
            assert f['error']['code']==-32603 and error in f['error']['message'],f
        else:
            assert 'result' in f,f
            return f['result']
    def reverse(method):
        while not pending:read()
        f=pending.pop(0)
        assert f['method']==method and f['params']['sessionId']=='R',f
        return f['id']
    target=dict(card='X',epoch=epoch,sessionId='R')
    rpc(1,'initialize',dict(cwd=os.getcwd(),provider='P',model='A',approvalRequests=True,capabilities=dict(userQuestions=True)))
    if mode!='default':rpc(2,'local/select',target,'unbound')
    assert rpc(3,'session/resume',dict(sessionId='R'))=={}
    if mode=='child':
        rpc(4,'local/select',target,'unbound')
        check_log('origin=subagent runtimeRoot=true')
        print('child denied',flush=True)
    else:
        q=reverse('user-question/ask')
        if mode=='default':
            rpc(4,'local/select',target,'unknown')
            print('default custom=unknown',flush=True)
        else:
            for i,extra in enumerate([dict(card='Y'),dict(sessionId='Z'),dict(epoch=epoch-1)],5):
                rpc(i,'local/select',{**target,**extra},'unbound')
            assert rpc(8,'local/select',target)['model']=='B'
            print('local badCard/badId/oldEpoch denied select=B',flush=True)
        send(id=q,result=dict(answers=[dict(id='q',selected=['a'])]))
        a=reverse('approval/request')
        send(id=a,result=dict(outcome='allowed-once'))
        check_log('sameAgent=true question=a approval=allowed-once')
        rpc(9,'session/wait',dict(sessionId='R'))
        if mode=='local':
            assert [(e['type'],e['data']['model']) for e in changes]==[('model/selection','B')]
            result=rpc(11,'local/compact',target)
            assert result['text']=='No compactable history yet.',result
            assert not any(e['type']=='user/message' for e in changes)
            rpc(12,'session/prompt',dict(sessionId='R',contentBlocks=[dict(type='text',text='probe')]))
            assert rpc(13,'local/steer',target)==dict(prepared='B',queued=1)
            assert rpc(14,'local/stop',target)==dict(status='idle',remaining=1)
            assert any(e['type']=='turn/end' and e['data']['reason']['kind']=='aborted' for e in changes)
            print('compact=null promptRoute=B steer=queued stop=aborted idle retained=1',flush=True)
        else:assert not changes
    assert [(f['method'],f['params']) for f in pending]==([('session.status',dict(sessionId='R',status=s)) for s in ('running','idle')] if mode=='local' else [])
    assert rpc(10,'shutdown',{})=={}
    check_log('release readers=0 disposed=1 opens=1 closes=1 append=end-seed')
    assert proc.wait(timeout=3)==0
    assert not proc.stderr.read()
    assert not proc.stdout.read()
    print(mode,'shutdown ok',flush=True)
print("Node 24.13.0 DSH 0.2.2-rc.1 Cordis 4.1.0 | compose disabled+insert")
for epoch,mode in enumerate(('default','local','local','child'),1):
    signal.alarm(10)
    with subprocess.Popen(command+[mode,str(epoch)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
        try:exercise(mode,proc)
        finally:
            if proc.poll() is None:proc.kill()
    signal.alarm(0)
