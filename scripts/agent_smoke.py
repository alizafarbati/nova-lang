"""Offline black-box acceptance tests. Run after cargo build --release."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

EXE = Path(__file__).resolve().parents[1] / 'target/release' / ('nova.exe' if os.name == 'nt' else 'nova')


class Agent(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def write(self, name, body):
        (self.root / name).write_bytes(body.encode())

    def read(self, name):
        return (self.root / name).read_bytes().decode()

    def call(self, *args, ok=True):
        r = subprocess.run([EXE, *args], cwd=self.root, capture_output=True, timeout=20)
        self.assertEqual(r.returncode, 0 if ok else 1, (args, r.stdout, r.stderr))
        data = json.loads(r.stdout)
        self.assertEqual(data['ok'], ok, data)
        return data['result' if ok else 'error']

    def test_stdio(self):
        def req(method, i, params):
            return json.dumps(dict(jsonrpc='2.0', id=i, method=method, params=params))
        msgs = [req('initialize', 1, dict(protocolVersion='2025-03-26', capabilities={}, clientInfo=dict(name='test', version='1'))),
                '{"jsonrpc":"2.0","method":"notifications/initialized"}',
                req('tools/list', 2, {}), req('ping', 3, {'pad': 'a' * 9500}),
                req('tools/call', 4, dict(name='nova_run', arguments=dict(source='print(42);')))]
        r = subprocess.run([EXE, 'mcp'], input=('\n'.join(msgs)+'\n').encode(), cwd=self.root, capture_output=True, timeout=20, check=True)
        replies = [json.loads(line) for line in r.stdout.splitlines()]
        self.assertEqual([d['id'] for d in replies], [1, 2, 3, 4])
        self.assertTrue(replies[1]['result']['tools'])
        self.assertIn('42', str(replies[3]['result']))

    def test_undo(self):
        self.write('old.txt', 'old\r\n')
        self.write('demo.nova', 'write_file("old.txt", "new"); write_file("new.txt","added");')
        plan = self.call('plan', 'demo.nova', '--json')
        key = plan['id']
        self.assertEqual(len(plan['files']), 2)
        self.assertEqual(self.read('old.txt'), 'old\r\n')
        self.call('apply', key, ok=False)
        self.assertFalse((self.root / 'new.txt').exists())
        self.call('apply', key, '--approve')
        self.assertEqual(self.read('new.txt'), 'added')
        self.call('apply', key, '--approve', ok=False)
        self.write('new.txt', 'later')
        self.call('undo', key, '--approve', ok=False)
        self.assertEqual(self.read('old.txt'), 'new')
        self.write('new.txt', 'added')
        self.call('undo', key, '--approve')
        self.assertEqual(self.read('old.txt'), 'old\r\n')
        self.assertFalse((self.root / 'new.txt').exists())

    def test_stale(self):
        self.write('data', 'one')
        self.write('demo.nova', 'write_file("out",read_file("data"));')
        for changed in ['data', 'demo.nova']:
            key = self.call('plan', 'demo.nova')['id']
            self.write(changed, 'two')
            self.call('apply', key, '--approve', ok=False)
            self.assertFalse((self.root / 'out').exists())

    def test_recover(self):
        self.write('demo.nova', 'write_file("a","1");write_file("b","2");')
        key = self.call('plan', 'demo.nova')['id']
        self.write('.nova-agent/'+key+'.status', 'applying')
        self.write('a', '1')
        self.call('recover', key, '--approve')
        self.assertFalse((self.root/'a').exists())

    def test_scope(self):
        for path in ['../outside.txt', '.nova-agent/metadata', '.git/config']:
            self.write('demo.nova', f'write_file("{path}", "x");')
            self.call('plan', 'demo.nova', ok=False)

    def test_fix(self):
        self.write('demo.nova', 'let a = "café"; prnt(a);\r\n')
        self.assertEqual(self.call('fix','demo.nova')['edits'][0]['replacement'], 'print')
        self.assertIn('prnt', self.read('demo.nova'))
        self.call('fix', 'demo.nova', '--apply')
        self.assertEqual(self.read('demo.nova'), 'let a = "café"; print(a);\r\n')


    def test_memory(self):
        self.call('memory','put','x','{"n":42}','--if-rev','0')
        self.call('memory','put','x','3','--if-rev','0',ok=False)
        self.assertEqual(self.call('memory','get','x')['value'], {'n':42})
        self.call('memory','delete','x','--if-rev','1')
        self.assertEqual(self.call('memory','list'), [])

    def test_flow(self):
        self.write('a.nova', 'print(20);')
        self.write('b.nova', 'print(22);')
        self.write('sum.nova','print(int(args()[0])+int(args()[1]));')
        steps = [dict(id='a',file='a.nova'),dict(id='b',file='b.nova'),dict(id='sum',file='sum.nova',needs=['a','b'])]
        self.write('flow.json', json.dumps(dict(name='demo',steps=steps)))
        result = self.call('flow','run','flow.json')
        self.assertEqual(result['outputs']['sum'].strip(),'42')
        self.assertEqual(self.call('flow','resume','flow.json'), result)
        self.write('a.nova','print(4);')
        self.call('flow','resume','flow.json',ok=False)
        steps[0]['needs']=['sum']
        self.write('flow.json',json.dumps(dict(name='demo',steps=steps)))
        self.call('flow','run','flow.json',ok=False)

    def test_provider(self):
        import sys
        self.write('mock.py', """
import sys, json
for line in sys.stdin:
    req=json.loads(line)
    if 'id' not in req: continue
    if req['method']=='initialize':
        result={'protocolVersion':'2025-03-26'}
    elif req['method']=='tools/list':
        result={'tools':[{'name':'extract','inputSchema':{'type':'object','required':['text','schema_json'],'properties':{'text':{'type':'string'},'schema_json':{'type':'string'}}}}]}
    else:
        result={'structuredContent':{'amount':int(req['params']['arguments']['text'])}}
    print(json.dumps(dict(jsonrpc='2.0',id=req['id'],result=result)),flush=True)
""")
        self.write('config.json', json.dumps(dict(command=sys.executable,args=['mock.py'],allow=['extract'],model_tool='extract',cost=2,budget=2,account='demo')))
        self.write('schema.json',json.dumps(dict(type='object',required=['amount'],properties=dict(amount=dict(type='integer')))))
        self.write('input','42')
        self.call('tools','list','config.json',ok=False)
        self.assertEqual(self.call('tools','list','config.json','--approve')['tools'][0]['name'],'extract')
        self.call('tools','call','config.json','other','schema.json','--approve',ok=False)
        self.call('tools','call','config.json','extract','schema.json','--approve',ok=False)
        args=['ai','extract','config.json','input','schema.json','--approve']
        self.assertEqual(self.call(*args)['data']['amount'],42)
        self.assertIn('budget',self.call(*args,ok=False))

    def test_openapi(self):
        self.write('api.json','{"paths":{"/items":{"get":{"operationId":"items"}}}}')
        self.assertEqual(self.call('tools','openapi','api.json')[0]['name'],'items')

    def test_agent(self):
        self.write('demo.nova','write_file("demo.txt","hello");')
        plan=self.call('agent','run','demo.nova')
        self.assertFalse((self.root/'demo.txt').exists())
        self.call('agent','apply',plan['output']['id'],'--approve')
        self.assertEqual(self.read('demo.txt'),'hello')
        self.assertEqual(self.call('agent','logs')[0]['status'],'finished')
        self.assertTrue(self.call('agent','catalog','print'))

    def test_scheduler(self):
        self.write('a.nova','print(42);')
        self.write('flow.json',json.dumps(dict(name='demo',steps=[dict(id='a',file='a.nova')])))
        self.call('jobs','add','tick','flow.json','3600','--approve')
        self.write('a.nova','print(43);')
        self.assertFalse(self.call('jobs','run-due')[0]['ok'])
        self.call('jobs','disable','tick')
        self.assertEqual(self.call('jobs','run-due'),[])
        self.call('jobs','enable','tick','--approve')
        self.assertTrue(self.call('jobs','run-due')[0]['ok'])
        self.assertEqual(self.call('jobs','run-due'),[])
        self.assertEqual(self.call('agent','status','flow.json')['output']['outputs']['a'].strip(),'43')

    def test_mcp_catalog(self):
        message=dict(jsonrpc='2.0', id=1, method='tools/call',params=dict(name='nova_catalog',arguments=dict(filter='range')))
        r=subprocess.run([EXE,'mcp'],input=json.dumps(message)+'\n',text=True,capture_output=True,cwd=self.root,timeout=10,check=True)
        body=json.loads(r.stdout)['result']['content'][0]['text']
        self.assertEqual(json.loads(body),['range(start, end)'])

    def test_memory_expiry(self):
        import time
        self.call('memory','put','expires','true','--ttl','1')
        time.sleep(1.05)
        self.call('memory','get','expires',ok=False)

    def test_manifest_integrity(self):
        self.write('demo.nova','write_file("out","v1");')
        key=self.call('plan','demo.nova')['id']
        path='.nova-agent/'+key+'.plan'
        self.write(path,self.read(path).replace('v1','v2'))
        self.call('apply',key,'--approve',ok=False)
        self.assertFalse((self.root/'out').exists())

    def test_invoice_review(self):
        rows = [{'id': str(i), 'amount': i*10} for i in range(1,9)]
        rows.extend([rows[0], {'id':'9', 'amount':9000}])
        self.write('invoices.json', json.dumps(rows))
        self.write('report.json', 'original')
        self.write('review.nova', '''
let seen = map();
let accepted = [];
let pending = [];
let duplicates = 0;
for row in json_parse(read_file("invoices.json")) {
    let key = row["id"];
    if has(seen, key) {
        duplicates = duplicates + 1;
    } else {
        seen[key] = true;
        if row["amount"] > 5000 {
            push(pending, key);
        } else {
            push(accepted, key);
        }
    }
}
write_file("report.json", json_stringify({"accepted":accepted, "pending":pending, "duplicates":duplicates}));
''')
        key = self.call('agent','run','review.nova')['output']['id']
        self.assertEqual(self.read('report.json'), 'original')
        self.call('agent','apply',key,'--approve')
        report = json.loads(self.read('report.json'))
        self.assertEqual(len(report['accepted']),8)
        self.assertEqual(report['pending'],['9'])
        self.assertEqual(report['duplicates'],1)
        self.assertEqual(self.call('plan','review.nova')['files'],[])
        self.call('agent','undo',key,'--approve')
        self.assertEqual(self.read('report.json'),'original')

if __name__ == '__main__':
    unittest.main(verbosity=2)
