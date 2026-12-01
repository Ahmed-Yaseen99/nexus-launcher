//! Public TCP reachability only. No account data, authorization or game I/O.
use serde_json::{json,Value};
use std::{io,net::{SocketAddr,TcpStream,ToSocketAddrs},process::{Child,Command,ExitStatus,Stdio},sync::{Mutex,atomic::{AtomicBool,Ordering},mpsc},time::{Duration,Instant}};

pub(crate) const MODE:&str="--nexus-connectivity-probe";
const HOSTS:[&str;2]=["login.live.com","xsts.auth.xboxlive.com"];
const PROBE:Duration=Duration::from_secs(3);
const WATCHDOG:Duration=Duration::from_secs(4);
const REFRESH:Duration=Duration::from_secs(30);
const FRESH:Duration=Duration::from_secs(10);
const STEP:Duration=Duration::from_millis(20);

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub(crate) enum LaunchNetwork {Unknown,Online,Offline}

#[derive(Debug,Clone,Copy,PartialEq,Eq)]
enum Verdict {Unknown,Online,NoInterface,Unreachable}
impl Verdict {
    fn exit_code(self)->i32 {match self {Self::Online=>0,Self::NoInterface=>20,Self::Unreachable=>21,Self::Unknown=>22}}
    fn from_exit(status:ExitStatus)->Self {match status.code(){Some(0)=>Self::Online,Some(20)=>Self::NoInterface,Some(21)=>Self::Unreachable,_=>Self::Unknown}}
    fn state(self)->&'static str {match self {Self::Unknown=>"unknown",Self::Online=>"online",_=>"offline"}}
    fn reason(self)->Option<&'static str> {match self {
        Self::NoInterface=>Some("No network interface is connected."),
        Self::Unreachable=>Some("Microsoft sign-in hosts did not answer within 3 seconds."),
        _=>None,
    }}
}

fn interface_up()->io::Result<bool> {
    use nix::libc;
    let mut head=std::ptr::null_mut();
    // getifaddrs allocates a list for the current network namespace. Only
    // local interface flags are inspected, not routes or address data.
    if unsafe { libc::getifaddrs(&mut head) } != 0 {return Err(io::Error::last_os_error());}
    struct List(*mut libc::ifaddrs);
    impl Drop for List {fn drop(&mut self) {unsafe {libc::freeifaddrs(self.0);}}}
    let list=List(head);
    let mut at=list.0;
    while let Some(link)=unsafe {at.as_ref()} {
        if link.ifa_flags & libc::IFF_UP as u32 != 0 && link.ifa_flags & libc::IFF_LOOPBACK as u32 == 0 {return Ok(true);}
        at=link.ifa_next;
    }
    Ok(false)
}

fn socket_connect(addresses:impl IntoIterator<Item=SocketAddr>,deadline:Instant)->bool {
    // Bound one black-holed address so another address family can still win.
    for addr in addresses.into_iter().take(12) {
        let remaining=deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {break;}
        if TcpStream::connect_timeout(&addr,remaining.min(Duration::from_millis(600))).is_ok() {return true;}
    }
    false
}
fn connect_host(host:&str,deadline:Instant)->bool {
    let Ok(addresses)=(host,443).to_socket_addrs() else {return false;};
    let addrs:Vec<_>=addresses.take(12).collect();
    let Some(first)=addrs.first() else {return false;};
    let first_is_v4=first.is_ipv4();
    let mut primary=addrs.iter().copied().filter(|addr|addr.is_ipv4()==first_is_v4);
    let mut alternate=addrs.iter().copied().filter(|addr|addr.is_ipv4()!=first_is_v4);
    let mut primary_turn=true;
    socket_connect(std::iter::from_fn(move||{
        primary_turn=!primary_turn;
        if !primary_turn {primary.next().or_else(||alternate.next())} else {alternate.next().or_else(||primary.next())}
    }),deadline)
}

fn sample(interface:io::Result<bool>,timeout:Duration,probe:fn(&str,Instant)->bool)->Verdict {
    if matches!(interface,Ok(false)) {return Verdict::NoInterface;}
    let deadline=Instant::now()+timeout;
    let (send,read)=mpsc::channel();
    let mut count=0;
    for host in HOSTS {
        let send=send.clone();
        if std::thread::Builder::new().name("nexus-connect-host".into()).spawn(move||{let _=send.send(probe(host,deadline));}).is_ok() {
            count+=1;
        }
    }
    drop(send);
    let mut answered=0;
    while answered<count {
        match read.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(true)=>return Verdict::Online,
            Ok(false)=>answered+=1,
            Err(mpsc::RecvTimeoutError::Timeout)=>break,
            Err(mpsc::RecvTimeoutError::Disconnected)=>return Verdict::Unknown,
        }
    }
    if count==HOSTS.len() {Verdict::Unreachable} else {Verdict::Unknown}
}

// Each Core-supervised helper is a separate process. The OS ends even a stuck
// resolver thread when it exits; no detached DNS workers remain in the launcher.
pub(crate) fn probe_exit_code()->i32 {sample(interface_up(),PROBE,connect_host).exit_code()}

fn spawn_probe()->io::Result<Child> {
    Command::new("/proc/self/exe").arg(MODE).env_clear().current_dir("/")
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

struct Probe {child:Child, deadline:Instant}
impl Probe {
    fn poll(&mut self,now:Instant)->Option<Verdict> {
        match self.child.try_wait() {
            Ok(Some(status))=>Some(Verdict::from_exit(status)),
            Ok(None) if now<self.deadline=>None,
            _=>Some(Verdict::Unknown),
        }
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        // try_wait reuses a collected exit status. Only kill this exact child
        // when it is still owned and has not been reaped.
        if !matches!(self.child.try_wait(),Ok(Some(_))) {let _=self.child.kill();}
        let _=self.child.wait();
    }
}

struct Observation {result:Verdict, at:Instant, walltime:String}
#[derive(Default)]
struct State {current:Option<Observation>, pending:Option<Probe>}
impl State {
    fn observe(&mut self,result:Verdict,at:Instant) {
        self.current=Some(Observation{result,at,walltime:chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis,true)});
    }
    fn settle(&mut self,now:Instant) {
        if let Some(result)=self.pending.as_mut().and_then(|probe|probe.poll(now)) {
            self.pending.take();self.observe(result,now);
        }
    }
    fn start(&mut self,launcher:fn()->io::Result<Child>,now:Instant) {
        debug_assert!(self.pending.is_none());
        match launcher() {Ok(child)=>self.pending=Some(Probe{child,deadline:now+WATCHDOG}),Err(_)=>self.observe(Verdict::Unknown,now)}
    }
    fn snapshot(&self)->Value {
        let Some(current)=&self.current else {return json!({"state":"unknown"});};
        let mut result=json!({"state":current.result.state(),"checkedAt":current.walltime});
        if let Some(reason)=current.result.reason(){result["reason"]=json!(reason);}
        result
    }
}

pub(crate) struct Monitor {state:Mutex<State>, launch_probe:fn()->io::Result<Child>}
impl Default for Monitor {fn default()->Self {Self{state:Mutex::new(State::default()),launch_probe:spawn_probe}}}
impl Monitor {
    pub(crate) fn tick(&self)->Value {
        let Ok(mut state)=self.state.lock() else {return json!({"state":"unknown"});};
        let now=Instant::now();state.settle(now);
        if state.pending.is_none() && state.current.as_ref().is_none_or(|current|now.duration_since(current.at)>=REFRESH) {
            state.start(self.launch_probe,now);
        }
        state.snapshot()
    }
    fn for_launch(&self,cancel:&AtomicBool)->io::Result<Verdict> {
        fn check(cancel:&AtomicBool)->io::Result<()> {
            if cancel.load(Ordering::Acquire) {Err(io::Error::new(io::ErrorKind::Interrupted,"Game launch cancelled"))} else {Ok(())}
        }
        check(cancel)?;
        {
            let Ok(mut state)=self.state.lock() else {return Ok(Verdict::Unknown);};
            let now=Instant::now();state.settle(now);
            if state.pending.is_none() {
                if let Some(current)=&state.current {
                    if current.result!=Verdict::Unknown && now.duration_since(current.at)<FRESH {return Ok(current.result);}
                }
                state.start(self.launch_probe,now);
            }
        }
        loop {
            check(cancel)?;
            {
                let Ok(mut state)=self.state.lock() else {return Ok(Verdict::Unknown);};
                state.settle(Instant::now());
                if state.pending.is_none() {return Ok(state.current.as_ref().map_or(Verdict::Unknown,|current|current.result));}
            }
            std::thread::sleep(STEP);
        }
    }
    pub(crate) fn launch_network(&self,cancel:&AtomicBool)->io::Result<LaunchNetwork> {
        Ok(match self.for_launch(cancel)? {
            Verdict::NoInterface|Verdict::Unreachable=>LaunchNetwork::Offline,
            Verdict::Online=>LaunchNetwork::Online,
            Verdict::Unknown=>LaunchNetwork::Unknown,
        })
    }
}

#[cfg(test)]
#[path="core_connectivity_tests.rs"]
mod tests;
