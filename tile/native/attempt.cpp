#include "attempt.hpp"
#include "system.hpp"

namespace t1 {
namespace {
// Message kinds, see service\src\signin.rs and wire.rs.
enum Kind : BYTE { Ask=32, Refused=33, Preparing=64, Touch=65, Missed=66, Granted=67, Denied=68, Tries=69 };
constexpr BYTE Magic[4]={'T','1','L','1'};
constexpr DWORD MaxAsk=1024, MaxBody=4096;

// SIDs travel as ASCII. Returns the length.
DWORD write(const Account& who, BYTE* out) noexcept {
    DWORD n=0;
    for(;who.sid[n];++n) out[n]=BYTE(who.sid[n]);
    return n;
}
bool read(const BYTE* text, DWORD size, Account* who) noexcept {
    wchar_t wide[Account::Most]={};
    if(size>ARRAYSIZE(wide)) return false;
    for(DWORD i=0;i<size;++i) wide[i]=text[i];
    return who->set(wide,size);
}

class Handle final {
    HANDLE h_;
public:
    explicit Handle(HANDLE h=nullptr) noexcept : h_(h==INVALID_HANDLE_VALUE ? nullptr : h) {}
    Handle(const Handle&)=delete;
    Handle& operator=(const Handle&)=delete;
    ~Handle() {if(h_) CloseHandle(h_);}
    HANDLE get() const noexcept {return h_;}
    explicit operator bool() const noexcept {return h_!=nullptr;}
};

// One connection to the service. Every wait ends early when `cancel` is set.
class Link final {
    HANDLE cancel_, pipe_=nullptr;
    Handle ready_;
    bool move(BYTE* data, DWORD size, bool out, DWORD patience) noexcept {
        while(size) {
            OVERLAPPED state={};
            state.hEvent=ready_.get();
            DWORD count=0;
            BOOL done=out ? WriteFile(pipe_,data,size,nullptr,&state) : ReadFile(pipe_,data,size,nullptr,&state);
            if(!done && GetLastError()!=ERROR_IO_PENDING) return false;
            HANDLE wait[]={state.hEvent,cancel_};
            DWORD first=WaitForMultipleObjects(cancel_ ? 2 : 1,wait,FALSE,patience);
            if(first!=WAIT_OBJECT_0) CancelIoEx(pipe_,&state);
            // Always wait for the end, because `state` and `data` are ours.
            if(!GetOverlappedResult(pipe_,&state,&count,TRUE) || first!=WAIT_OBJECT_0 || !count || count>size)
                return false;
            data+=count; size-=count;
        }
        return true;
    }
public:
    explicit Link(HANDLE cancel) noexcept : cancel_(cancel), ready_(CreateEventW(nullptr,TRUE,FALSE,nullptr)) {}
    Link(const Link&)=delete;
    Link& operator=(const Link&)=delete;
    ~Link() {if(pipe_) CloseHandle(pipe_);}
    // Why::None means connected, NotReady means try again later.
    Why connect() noexcept {
        const sys::Service service=sys::service();
        if(!service.installed || !ready_) return Why::Unavailable;
        if(!service.pid) return Why::NotReady;
        HANDLE pipe=CreateFileW(sys::pipe(),GENERIC_READ|GENERIC_WRITE,0,nullptr,OPEN_EXISTING,
                                FILE_FLAG_OVERLAPPED|SECURITY_SQOS_PRESENT|SECURITY_IDENTIFICATION,nullptr);
        if(pipe==INVALID_HANDLE_VALUE) {
            DWORD error=GetLastError();
            return error==ERROR_PIPE_BUSY || error==ERROR_FILE_NOT_FOUND ? Why::NotReady : Why::Unavailable;
        }
        pipe_=pipe;
        ULONG owner=0;
        // Another program could have taken the name before the service started.
        return GetNamedPipeServerProcessId(pipe_,&owner) && owner==service.pid ? Why::None : Why::Unavailable;
    }
    bool send(Kind kind, const BYTE* body, DWORD size) noexcept {
        BYTE raw[12+MaxAsk]={};
        if(size>MaxAsk) return false;
        CopyMemory(raw,Magic,4);
        raw[4]=kind;
        CopyMemory(raw+8,&size,4);
        if(size) CopyMemory(raw+12,body,size);
        return move(raw,12+size,true,10'000);
    }
    bool receive(BYTE* kind, Secret& body) noexcept {
        BYTE head[12]={};
        DWORD size=0;
        if(!move(head,sizeof(head),false,sys::timing().silence)) return false;
        CopyMemory(&size,head+8,4);
        if(memcmp(head,Magic,4)!=0 || head[5] || head[6] || head[7] || size>MaxBody) return false;
        *kind=head[4];
        return body.allocate(size) && move(body.data(),size,false,10'000);
    }
    // The service hangs up when it has read everything.
    void finish() noexcept {
        BYTE rest=0;
        move(&rest,1,false,5'000);
    }
};
// Keep the DLL loaded for as long as its thread runs.
bool spawn(LPTHREAD_START_ROUTINE entry, void* data) noexcept {
    HMODULE self=nullptr;
    if(!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,reinterpret_cast<PCWSTR>(entry),&self)) return false;
    Handle thread(CreateThread(nullptr,0,entry,data,0,nullptr));
    if(!thread) {FreeLibrary(self); return false;}
    return true;
}
[[noreturn]] void leave(LPTHREAD_START_ROUTINE entry) noexcept {
    HMODULE self=nullptr;
    GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS|GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                       reinterpret_cast<PCWSTR>(entry),&self);
    FreeLibraryAndExitThread(self,0);
}

// Milliseconds that the Mac was awake. A night asleep must not use up any patience.
ULONGLONG awake() noexcept {
    ULONGLONG now=0;
    QueryUnbiasedInterruptTime(&now);
    return now/10'000;
}

struct Report : Counted<Report> { DWORD codes[2]; Account who; };
DWORD WINAPI report(void* raw) noexcept {
    {
        auto* data=static_cast<Report*>(raw);
        BYTE body[sizeof(data->codes)+Account::Most];
        CopyMemory(body,data->codes,sizeof(data->codes));
        const DWORD size=sizeof(data->codes)+write(data->who,body+sizeof(data->codes));
        const ULONGLONG end=awake()+5'000;
        for(;;) {
            Link link(nullptr);
            Why why=link.connect();
            if(why==Why::None) {
                if(link.send(Refused,body,size)) link.finish();
                break;
            }
            if(why!=Why::NotReady || awake()>end) break;
            Sleep(10);
        }
        data->release();
    }
    leave(report);
}
} // namespace

void Attempt::publish(Phase phase, Why why, const Account& who) noexcept {
    AcquireSRWLockExclusive(&lock_);
    if(window_) {
        news_.phase=phase;
        news_.why=why;
        news_.who=who;
        if(phase==Phase::Missed && news_.missed<0xff) ++news_.missed;
        PostMessageW(window_,message_,0,0);
    }
    ReleaseSRWLockExclusive(&lock_);
}
void Attempt::count(BYTE tries, BYTE most) noexcept {
    AcquireSRWLockExclusive(&lock_);
    news_.tries=tries<most ? tries : most;
    news_.most=most;
    ReleaseSRWLockExclusive(&lock_);
}
void Attempt::cancel() noexcept {
    AcquireSRWLockExclusive(&lock_);
    window_=nullptr;
    grant_.clear();
    ReleaseSRWLockExclusive(&lock_);
    SetEvent(cancel_);
}
News Attempt::news() noexcept {
    AcquireSRWLockShared(&lock_);
    News out=news_;
    ReleaseSRWLockShared(&lock_);
    return out;
}
bool Attempt::take(Secret& out) noexcept {
    AcquireSRWLockExclusive(&lock_);
    out.take(grant_);
    ReleaseSRWLockExclusive(&lock_);
    return static_cast<bool>(out);
}
// One connection, up to its final answer. `who` is set if that is about one person.
Why Attempt::ask(Account* who) noexcept {
    Link link(cancel_);
    Why why=link.connect();
    if(why!=Why::None) return why;
    BYTE wanted[1+Accounts::Most*(1+Account::Most)]={BYTE(scope_)};
    static_assert(sizeof(wanted)<=MaxAsk && Account::Most<=0xff);
    DWORD size=1;
    for(DWORD i=0;i<accounts_.count;++i) {
        const DWORD n=write(accounts_.list[i],wanted+size+1);
        wanted[size]=BYTE(n);
        size+=1+n;
    }
    if(!link.send(Ask,wanted,size)) return Why::Unavailable;
    for(;;) {
        BYTE kind=0;
        Secret body;
        if(!link.receive(&kind,body)) return Why::Unavailable;
        switch(kind) {
        case Preparing: publish(Phase::Preparing); break;
        case Touch: publish(Phase::Touch); break;
        case Missed: publish(Phase::Missed); break;
        case Tries:
            if(body.size()!=2) return Why::Unavailable;
            count(body.data()[0],body.data()[1]);
            break;
        case Granted: {
            AcquireSRWLockExclusive(&lock_);
            // After a cancel the password is wiped here, with `body`.
            if(window_) grant_.take(body);
            ReleaseSRWLockExclusive(&lock_);
            publish(Phase::Granted);
            return Why::None;
        }
        case Denied:
            if(!body.size() || !body.data()[0] || body.data()[0]>BYTE(Why::NotHere)) return Why::Unavailable;
            if(body.size()>1 && !read(body.data()+1,body.size()-1,who)) return Why::Unavailable;
            return static_cast<Why>(body.data()[0]);
        default: return Why::Unavailable;
        }
    }
}
void Attempt::run() noexcept {
    const ULONGLONG end=awake()+sys::timing().patience;
    for(;;) {
        Account who;
        Why why=ask(&who);
        if(why==Why::None) {
            // Normally the screen takes the password at once and cancels.
            if(WaitForSingleObject(cancel_,sys::timing().expire)==WAIT_OBJECT_0) return;
            AcquireSRWLockExclusive(&lock_);
            grant_.clear();
            ReleaseSRWLockExclusive(&lock_);
            return;
        }
        if(why==Why::NotReady && awake()>=end) why=Why::Unavailable;
        if(why!=Why::NotReady) return publish(Phase::Ended,why,who);
        if(WaitForSingleObject(cancel_,sys::timing().retry)!=WAIT_TIMEOUT) return;
    }
}
DWORD WINAPI Attempt::enter(void* raw) noexcept {
    auto* self=static_cast<Attempt*>(raw);
    self->run();
    self->release();
    leave(enter);
}
Attempt* Attempt::start(HWND window, UINT message, Scope scope, const Accounts& accounts) noexcept {
    auto* self=make<Attempt>(window,message,scope,accounts);
    if(!self) return nullptr;
    self->news_.phase=Phase::Preparing;
    self->cancel_=CreateEventW(nullptr,TRUE,FALSE,nullptr);
    if(self->cancel_) {
        self->retain();
        if(spawn(enter,self)) return self;
        self->release();
    }
    self->release();
    return nullptr;
}
void report_refusal(const Account& who, DWORD status, DWORD detail) noexcept {
    auto* data=make<Report>();
    if(!data) return;
    data->codes[0]=status;
    data->codes[1]=detail;
    data->who=who;
    if(!spawn(report,data)) data->release();
}
} // namespace t1
