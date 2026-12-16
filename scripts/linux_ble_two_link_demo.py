#!/usr/bin/env python3
"""A -> Linux BLE relay B -> C over two L2CAP channels; A/C share one host.

Every node/route is loopback-only. SSH manages processes; Bluetooth carries
both relay hops. No power, Wi-Fi, pairing or global discoverability changes.
"""
import argparse
from datetime import datetime, timezone
import json
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time

import lan_demo
import linux_ble_demo
from lan_demo import Node, require
from linux_ble_demo import Adapter, CONTROL, READ, remote, wait
from macos_ble_adapter import MacAdapter

# Runs on host C: print one JSON line per node-log row, stamped with that host's clock.
TAIL = """import json,os,sys,time
r=json.load(sys.stdin);root=r['root'];assert os.path.dirname(root)=='/tmp' and os.path.basename(root).startswith('pw-net-')
print(json.dumps({'hello':time.time()}),flush=True);off=0;buf=b''
while True:
 try:
  with open(root+'/node.log','rb') as h:h.seek(off);d=h.read()
 except FileNotFoundError:break
 now=time.time();off+=len(d);buf+=d;*lines,buf=buf.split(b'\\n')
 for l in lines:
  try:x=json.loads(l)
  except ValueError:continue
  print(json.dumps({'t':now,'event':x.get('event'),'message_id':x.get('details',{}).get('message_id')}),flush=True)
 time.sleep(.1)
"""
# Runs on the relay host: record CPU with vmstat in the node's temp folder.
VMSTAT_START = """import json,os,subprocess,sys
r=json.load(sys.stdin);root=r['root'];assert os.path.dirname(root)=='/tmp' and os.path.basename(root).startswith('pw-net-')
p=subprocess.Popen(['vmstat','-n','-t','2'],stdout=open(root+'/vmstat.txt','w'),stderr=subprocess.STDOUT,stdin=subprocess.DEVNULL,start_new_session=True)
import time;open(root+'/vmstat.pid','w').write(str(p.pid))
t=subprocess.Popen(['sh','-c',"top -b -d 2 -w 200 -o %CPU | awk '/^top -/{n=0} {n++} n<=13{print;fflush()}' > "+root+"/top.txt"],stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL,start_new_session=True)
open(root+'/top.pid','w').write(str(t.pid));print(json.dumps({'pid':p.pid,'epoch':time.time()}))
"""
VMSTAT_STOP = """import json,os,signal,subprocess,sys
r=json.load(sys.stdin);root=r['root'];assert os.path.dirname(root)=='/tmp' and os.path.basename(root).startswith('pw-net-')
pid=int(open(root+'/vmstat.pid').read())
if 'vmstat' in subprocess.run(['ps','-p',str(pid),'-o','command='],capture_output=True,text=True).stdout:os.kill(pid,signal.SIGTERM)
try:os.killpg(int(open(root+'/top.pid').read()),signal.SIGTERM)
except OSError:pass
print(open(root+'/vmstat.txt').read());print('=====TOP=====');print(open(root+'/top.txt').read())
"""


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--config',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    parser.add_argument('--keep-logs',type=Path,help='copy every node and adapter log from every host into this folder before cleanup; after a failed run it also saves a snapshot at the failure, waits 10 s, and saves the status of A and B')
    parser.add_argument('--light-polling',action='store_true',help='load the remote hosts less: poll every 2 s (status polls while nodes start: 1 s) and reuse one SSH connection per host (ControlMaster)')
    parser.add_argument('--cpu-log',action='store_true',help='record vmstat 2 on the relay host during the run and put it in the report (and in --keep-logs as B-vmstat.txt)')
    parser.add_argument('--receipt-timing',action='store_true',help='time every send, and watch A\'s local node log every 0.1 s to timestamp each receipt as A sees it (no remote calls)')
    parser.add_argument('--long-sends',type=int,default=0,help='measurement only, not a proof: once routes are set, send this many texts A to C with a 10 s timeout (the CLI maximum) (the proof uses 3 s), record each round trip, and stop')
    parser.add_argument('--send-timeout-ms',type=int,default=6000,help='how long each send that should succeed waits for its receipt (default 6000; two LE hops on a weak link take about 3 s; was 3000 before 21 Nov 2026)')
    args=parser.parse_args();config=json.loads(args.config.read_text())
    require(1000<=args.send_timeout_ms<=10000,'--send-timeout-ms must be 1000..10000 (the CLI maximum)')
    lan_demo.SEND_TIMEOUT_MS=args.send_timeout_ms
    started=time.monotonic()
    nodes=[Node(spec) for spec in config['nodes']];a,b,c=nodes
    require([n.name for n in nodes]==list('ABC'),'need nodes A/B/C')
    mac=bool(config.get('mac_app'))
    if mac:require(a.ssh is None and b.ssh and c.ssh and b.ssh!=c.ssh,'need local Mac A and separate remote B/C hosts')
    else:require(a.ssh==c.ssh and a.ssh!=b.ssh,'A/C must share one host, B another')
    require(all(n.address=='127.0.0.1' for n in nodes),'nodes must be loopback-only')
    marks={}
    def mark(name):marks[name]=round(time.monotonic()-started,2)
    report={'started_epoch':time.time(),'test':'three-host-desktop-ble-relay' if mac else 'two-channel-linux-ble-relay','passed':False,'utc':datetime.now(timezone.utc).isoformat(),
        'topology':'Mac A -> Pi B -> Linux C; both hops LE L2CAP' if mac else 'A/C share endpoint host; B on relay host; A-B and B-C both LE L2CAP',
        'internet_isolation':'not measured; WAN remains connected','send_timeout_ms':args.send_timeout_ms,'first_channel_wait_s':40 if mac else 60,'checks':[],'adapters':[]}
    adapters=[]
    controls=[]
    control_dir=None
    if args.light_polling:
        lan_demo.START_POLL=1.0;linux_ble_demo.POLL=2.0
        control_dir=tempfile.mkdtemp(prefix='pw-cm-',dir='/tmp')
        lan_demo.SSH_OPTIONS=['-o','ControlMaster=auto','-o','ControlPersist=600','-o','ControlPath='+control_dir+'/%C']
        for node in nodes:
            if node.ssh:
                # Open the shared connection now, with the node's own strict host-key options.
                subprocess.run(node.command('pass'),capture_output=True,text=True,check=True,timeout=30)
                controls.append(node)
    vmstat_root=[];sends=[];watch={'rows':[],'stop':False,'thread':None}
    def watch_a():
        # A's node runs on this Mac, so reading its log costs the Pi nothing.
        offset=0;buffer=b''
        while True:
            stopping=watch['stop']
            try:
                with open(a.root+'/node.log','rb') as handle:
                    handle.seek(offset);data=handle.read()
                offset+=len(data);buffer+=data
                *lines,buffer=buffer.split(b'\n')
                now=time.monotonic()-started
                for line in lines:
                    try:row=json.loads(line)
                    except ValueError:continue
                    watch['rows'].append({'t':round(now,2),'utc':datetime.now(timezone.utc).isoformat(timespec='milliseconds'),'event':row.get('event'),'message_id':row.get('details',{}).get('message_id')})
            except FileNotFoundError:pass
            if stopping:return
            time.sleep(.1)
    cwatch={'rows':[],'process':None,'thread':None,'hello':None}
    def watch_c():
        # Host C's node log, streamed over one SSH session to the workstation (not the relay host).
        process=cwatch['process']
        for line in process.stdout:
            try:row=json.loads(line)
            except ValueError:continue
            row['m1_recv_epoch']=time.time()
            if 'hello' in row:cwatch['hello']=row;continue
            cwatch['rows'].append(row)
    if args.receipt_timing:
        original_send=Node.send
        def timed_send(self,destination,message,succeeds=True):
            begin=time.monotonic()-started;outcome='ok'
            try:return original_send(self,destination,message,succeeds)
            except BaseException as error:outcome='failed: '+str(error)[:80];raise
            finally:sends.append({'from':self.name,'to':destination.name,'expect_success':succeeds,'start_t':round(begin,2),'cli_seconds':round(time.monotonic()-started-begin,2),'outcome':outcome,'text':message[:30]})
        Node.send=timed_send
    def passed(name,ok=True):
        require(ok,name);report['checks'].append(name);print('PASS '+name,flush=True)
    def ports(node,count):
        helper='''import socket,json
sockets=[]
try:
 for _ in range('''+str(count)+'''):
  s=socket.socket();s.bind(('127.0.0.1',0));sockets.append(s)
 print(json.dumps(['127.0.0.1:'+str(s.getsockname()[1]) for s in sockets]))
finally:
 for s in sockets:s.close()
'''
        result=subprocess.run(node.command(helper),capture_output=True,text=True,check=True,timeout=15)
        return json.loads(result.stdout)
    def start(node,command):
        adapter=Adapter(node,command,len(adapters));adapters.append(adapter);return adapter
    def client(node,local):
        if mac and node is a:
            adapter=MacAdapter(node,config['mac_app'],local,len(adapters));adapters.append(adapter);adapter.start();return adapter
        command=[config['endpoint_ble_binary'],'connect','--local',local,'--node',node.status['listen']]
        if config.get('relay_peer'):command+=['--peer',config['relay_peer']]
        return start(node,command)
    def ready(adapter,local):
        return sum(row.get('event')=='link_up' and row.get('details',{}).get('local')==local for row in adapter.rows())
    def route(source,destination,via):
        source.cli('route','--socket',source.root+'/control.sock','--to',destination.identity['id'],'--via',via)
    def toggle(enabled):
        response=json.loads(remote(b,CONTROL,{'root':b.root,'request':{'command':'relay','enabled':enabled}}))
        require(response['ok'],'relay control failed')
    def text(label):
        value=label
        while len((value+' café 🌍').encode())<=512:value+=' café 🌍'
        return value+'.'*(512-len(value.encode()))
    try:
        for node in nodes:node.prepare()
        report['nodes']=[{'name':n.name,**n.info} for n in nodes]
        if args.cpu_log:
            before=time.time();pi=json.loads(remote(b,VMSTAT_START,{'root':b.root}));after=time.time()
            vmstat_root.append(b);report['vmstat_started_at_s']=round(time.monotonic()-started,1)
            report['clock']={'m1_epoch_before_call':before,'relay_epoch':pi['epoch'],'m1_epoch_after_call':after,'relay_minus_m1_s':round(pi['epoch']-(before+after)/2,2)}
        for node in nodes:node.start(nodes)
        if args.receipt_timing:
            watch['thread']=threading.Thread(target=watch_a,daemon=True);watch['thread'].start()
            cwatch['process']=subprocess.Popen(c.command(TAIL),stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL,text=True)
            cwatch['process'].stdin.write(json.dumps({'root':c.root}));cwatch['process'].stdin.close()
            cwatch['thread']=threading.Thread(target=watch_c,daemon=True);cwatch['thread'].start()
        ba,bc=ports(b,2);la=ports(a,1)[0];lc,excess=ports(c,2)
        if a.ssh==c.ssh:require(len({la,lc,excess})==3,'port allocation collided; repeat the run')
        if mac:
            binary=Path(config['mac_app'])/'Contents/MacOS/pathweft-ble'
            report['mac_bundle_sha256']=hashlib.sha256(binary.read_bytes()).hexdigest()
            report['mac_build_scope']='preserved earlier authorized central build; app was not rebuilt or re-signed'
        server=start(b,[config['relay_ble_binary'],'serve','--local',ba,'--local',bc,'--node',b.status['listen']])
        wait('relay advertising',lambda:server.count('advertising'))
        mark('first_client_started');first=client(a,la)
        try:wait('first relay channel',lambda:ready(server,ba),40 if mac else 60)
        except TimeoutError:
            if mac and not first.rows():
                report.update(result='blocked',reason='Preserved Mac app produced no Bluetooth callbacks; OS consent may be pending')
                print('BLOCKED '+report['reason'],flush=True);return
            raise
        mark('first_channel_open');wait('A local channel',first.local,60)
        second=client(c,lc)
        wait('second relay channel',lambda:ready(server,bc),60);wait('C local channel',second.local,60)
        mark('both_channels_open');passed('two simultaneous radio channels opened at distinct loopback next hops')
        for destination in [b,c]:route(a,destination,la)
        for destination in [a,b]:route(c,destination,lc)
        route(b,a,ba);route(b,c,bc)
        if args.long_sends:
            report['long_sends']=[]
            for index in range(args.long_sends):
                begin=time.monotonic()-started
                result=a.call('run',args=['send','--socket',a.root+'/control.sock','--to',c.identity['id'],'--message',text('long send %d'%index),'--timeout-ms','10000'])
                report['long_sends'].append({'index':index,'start_t':round(begin,2),'cli_seconds':round(time.monotonic()-started-begin,2),'code':result['code'],'stdout':result['stdout'].strip()[:200],'stderr':result['stderr'].strip()[:200]})
                print('long send',report['long_sends'][-1],flush=True)
            report['result']='long-send measurement only; not a proof run';return
        outgoing,incoming=text('A via two radio hops to C'),text('C via two radio hops to A')
        mark('first_sends_start');a.send(c,outgoing);c.send(a,incoming);mark('first_sends_done')
        passed('512-byte text and authenticated receipts crossed both radio hops in both directions')
        for node,expected in [(a,incoming),(c,outgoing)]:
            rows=[json.loads(line) for line in node.call('log')['log'].splitlines()]
            passed(node.name+' recovered exact UTF-8',any(r.get('event')=='text_received' and r['details'].get('text')==expected for r in rows))
        status=b.inspect();report['initial_relay_counters']=status
        passed('B relayed both texts and receipts',status['forwarded']>=4 and status['delivered_texts']==0)
        passed('relay diagnostics contain no relayed private text',all(t not in b.call('log')['log'] for t in [outgoing,incoming]))
        for local in [ba,bc]:
            rows=[r for r in server.rows() if r.get('details',{}).get('local')==local]
            passed('both frame directions used '+local,all(any(r.get('event')==e for r in rows) for e in ['inbound','outbound']))
        extra=client(c,excess)
        wait('excess connection rejected',lambda:server.count('channel_rejected'),45)
        a.send(c,'two links survive an excess connection')
        extra.stop();passed('third connection rejected while both existing channels kept working')
        toggle(False);a.send(c,'relay disabled: must fail',succeeds=False);b.send(c,"relay owner's own message")
        passed('relay opt-out blocks transit while preserving owner messaging');toggle(True)
        before=server.count('channel_closed');first.stop()
        wait('first channel closed',lambda:server.count('channel_closed')>before)
        b.send(c,'second channel remains usable');c.send(b,'return on second channel')
        a.send(c,'first channel is stopped',succeeds=False)
        passed('one channel can stop without breaking the other')
        before=ready(server,ba);first=client(a,la)
        wait('first channel reuses its route port',lambda:ready(server,ba)>before,60)
        wait('A reconnected',first.local,60)
        a.send(c,'relay restored after first channel loss');c.send(a,'return after first channel loss')
        passed('first channel reconnect reuses configured routes and restores two-hop delivery')
        passed('second client remained connected during first-channel recovery',second.count('scanning')==1)
        server.stop();wait('A notices stopped relay',lambda:first.count('link_down'))
        wait('C notices stopped relay',lambda:second.count('link_down'))
        a.send(c,'relay stopped',succeeds=False);c.send(a,'return relay stopped',succeeds=False)
        passed('stopping relay adapter blocks delivery both directions')
        report['final_relay_counters']=b.inspect();report['passed']=True
    except Exception as error:
        report['error']=str(error);raise
    finally:
        errors=[];report['body_ended_at_s']=round(time.monotonic()-started,1);calls_in_body=len(lan_demo.SSH_LOG)
        def save_logs(suffix=''):
            if not args.keep_logs:return
            args.keep_logs.mkdir(parents=True,exist_ok=True)
            for adapter in adapters:
                try:
                    raw=adapter.path.read_text() if hasattr(adapter,'path') else remote(adapter.node,READ,{'root':adapter.node.root,'log':adapter.log})
                    (args.keep_logs/(adapter.node.name+'-'+adapter.log+suffix)).write_text(raw)
                except Exception as error:errors.append('keep adapter log: '+str(error))
            for node in nodes:
                try:
                    if node.root:(args.keep_logs/(node.name+'-node.log'+suffix)).write_text(node.call('log')['log'])
                except Exception as error:errors.append('keep node log: '+str(error))
        if args.keep_logs and report.get('error'):
            # Snapshot at the failure, wait, so a late arrival can be told from a loss.
            save_logs('.at-failure');time.sleep(10)
            for node in (a,b):
                try:(args.keep_logs/(node.name+'-status.after-10s.json')).write_text(json.dumps(node.inspect(),indent=1))
                except Exception as error:errors.append('keep status: '+str(error))
        if watch['thread']:
            watch['stop']=True;watch['thread'].join(5)
        if cwatch['process']:
            cwatch['process'].terminate();cwatch['thread'].join(5);cwatch['process'].wait(10)
        for adapter in reversed(adapters):
            try:adapter.stop()
            except Exception as error:errors.append('adapter: '+str(error))
        if vmstat_root:
            try:
                text=remote(b,VMSTAT_STOP,{'root':b.root});text,_,top=text.partition('=====TOP=====\n');report['pi_vmstat']=text.splitlines();report['pi_top']=top.splitlines()
                if args.keep_logs:
                    args.keep_logs.mkdir(parents=True,exist_ok=True);(args.keep_logs/'B-vmstat.txt').write_text(text);(args.keep_logs/'B-top.txt').write_text(top)
            except Exception as error:errors.append('vmstat: '+str(error))
        save_logs()
        for adapter in adapters:
            try:report['adapters'].append({'node':adapter.node.name,'log':adapter.log,'events':adapter.rows()})
            except Exception as error:errors.append('adapter logs: '+str(error))
        for node in reversed(nodes):
            try:node.cleanup()
            except Exception as error:errors.append(node.name+': '+str(error))
        counts={}
        for _,target in lan_demo.SSH_LOG:counts[target]=counts.get(target,0)+1
        report['ssh_calls']={'in_test_body_total':calls_in_body,'by_target':counts,'total':sum(counts.values()),'light_polling':args.light_polling,
            'marks_s':marks,'times_s':[[round(t-started,2),target] for t,target in lan_demo.SSH_LOG]}
        if args.receipt_timing:report['receipt_timing']={'c_hello':cwatch['hello'],'c_node_log_rows':cwatch['rows'],'sends':sends,'a_node_log_rows':[r for r in watch['rows'] if r['event'] in('originated','delivery_confirmed','ignored_receipt','text_received')]}
        report['seconds']=round(time.monotonic()-started,1)
        for node in controls:
            try:subprocess.run(['ssh','-o','ControlPath='+control_dir+'/%C','-O','exit',node.ssh],capture_output=True,text=True,timeout=15)
            except Exception as error:errors.append('ssh control exit: '+str(error))
        if control_dir:shutil.rmtree(control_dir,ignore_errors=True)
        report['cleanup_errors']=errors
        if errors:report['passed']=False
        args.report.write_text(json.dumps(report,indent=2,ensure_ascii=False)+'\n')
        if errors:raise RuntimeError('Cleanup failed: '+'; '.join(errors))


if __name__=='__main__':main()
