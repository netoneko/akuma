"""httpd_visitors.py PORT BIG_FILE: is httpd still quick for the others while some visitors are slow?

Wants on the guest: /public/index.html, /public/big.bin (a copy of BIG_FILE, some MB), /public/cgi-bin/echo.sh (prints method,
query and stdin) and /public/cgi-bin/slow.sh (sleeps 3 s, prints "slept"). Four visitors ask 200 times for the page. Not more at
once: the kernel holds at most 8 callers that nobody has accepted yet (MAX_BACKLOG), and the rest are reset whatever the server does."""
import socket,sys,threading,time
P=int(sys.argv[1])
def get(path,slow=0,method='GET',body=b''):
    s=socket.create_connection(('127.0.0.1',P),timeout=20); t=time.monotonic(); s.sendall(f'{method} {path} HTTP/1.0\r\nContent-Length: {len(body)}\r\n\r\n'.encode()+body); d=b''
    while True:
        b=s.recv(65536)
        if not b: break
        d+=b
        if slow: time.sleep(slow)
    s.close(); return d,time.monotonic()-t
def fifty(name):
    T=[];bad=[];n=iter(range(200)); lock=threading.Lock()
    def work():
        while True:
            with lock:
                if next(n,None) is None: return
            try:
                d,t=get('/'); T.append(t)
                if not d.startswith(b'HTTP/1.0 200'): bad.append(d[:40])
            except Exception as e: bad.append(repr(e)[:60])
    th=[threading.Thread(target=work) for _ in range(4)]; t0=time.monotonic(); [x.start() for x in th]; [x.join() for x in th]; T.sort()
    print(f'{name:30} ok {200-len(bad)}/200  median {1000*T[len(T)//2]:.1f} ms  95% {1000*T[int(len(T)*.95)]:.1f}  worst {1000*T[-1]:.0f} ms  total {time.monotonic()-t0:.2f} s',bad[:1],flush=True)
print('page',get('/')[0][:60]); print('404',get('/nope')[0][:24]); print('traversal',get('/../etc/passwd')[0][:26])
big=open(sys.argv[2],'rb').read(); d,t=get('/big.bin'); print('big file whole and right',d.split(b'\r\n\r\n',1)[1]==big,f'{t:.2f} s')
print('cgi post',get('/cgi-bin/echo.sh?a=1',method='POST',body=b'hello')[0][-40:])
fifty('nobody else')
q=[socket.create_connection(('127.0.0.1',P)) for _ in range(5)]; time.sleep(.2); fifty('5 silent visitors'); [x.close() for x in q]
r=[]; th=threading.Thread(target=lambda:r.append(get('/big.bin',slow=.05))); th.start(); time.sleep(.3); fifty('1 slow reader of a big file'); th.join(); print('slow reader got it right',r[0][0].split(b'\r\n\r\n',1)[1]==big)
r=[]; th=[threading.Thread(target=lambda:r.append(get('/cgi-bin/slow.sh'))) for _ in range(5)]; [x.start() for x in th]; time.sleep(.3); fifty('5 scripts that sleep 3 s'); [x.join() for x in th]; print('scripts',[(x[0][-7:],round(x[1],1)) for x in r])
t=[]; th=[threading.Thread(target=lambda:t.append(get('/big.bin')[1])) for _ in range(4)]; [x.start() for x in th]; fifty('4 fast downloads of 3 MB'); [x.join() for x in th]; print('downloads',[round(x,2) for x in t])
