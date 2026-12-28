// Offline tests of the sign-in tile. This program plays both the Windows
// sign-in screen and the T1 service. No sensor, no real service, no real
// password, nothing registered, no administrator rights.
//
//   T1TileContract.exe      all tests
//   T1TileContract.exe live <pipe> <pid> <logon|unlock> <accepts|refuses> <tile> (<sid> <user> <password>)...
//       One sign-in with the real service code, used by service\src\tile_test.rs.
//       The screen shows these accounts, at most five, and all of them have
//       Touch ID. Number <tile> is selected, counted from 0. Every domain is "PC".
//       "refuses" plays a Windows that does not accept the password.
//       0: signed in with exactly that account's data. Prints whose, as a SID.
//       1: wrong data, or data from a wrong tile. 2: cannot start. 3: no answer.
//       4: no sign-in. Prints what the selected tile says.
#include <initguid.h>
#include "host.hpp"
#include <sddl.h>
#include <stdlib.h>
volatile LONG t1::objects=0;
using namespace t1;
using namespace host;

namespace {
unsigned checks=0;
#define CHECK(expr) do { ++checks; if(!(expr)) { \
    fprintf(stderr,"FAIL line %d: %s\n",__LINE__,#expr); return false; } } while(false)

constexpr PCWSTR Me=L"S-1-5-21-1-2-3-1001", Other=L"S-1-5-21-1-2-3-1002", Third=L"S-1-12-1-1-2-3-4";
struct Person { PCWSTR sid, user, password, domain=L"PC"; };
constexpr Person A={Me,L"someone",L"p\u00e4ss \U0001F600 word"}, B={Other,L"other",L"quite different"};
// A Microsoft account, and one that only looks like it.
constexpr Person Online={Me,L"someone@example.com",L"p\u00e4ss \U0001F600 word",L"MicrosoftAccount"},
    Alike={Me,L"someone",L"quite different",L"MICROSOFTACCOUNTS"};
Setup* setup=nullptr;

Account account(PCWSTR sid) {
    Account out;
    out.set(sid,wcslen(sid));
    return out;
}
// Who has a finger and a stored password.
void listed(std::initializer_list<PCWSTR> sids) {
    setup->accounts={};
    for(PCWSTR sid : sids) setup->accounts.add(account(sid));
}
void reset() {
    static unsigned number=0;
    *setup={};
    setup->allowed=true;
    listed({Me});
    swprintf(setup->pipe,200,L"\\\\.\\pipe\\T1WinBridge.TileTest.%lu.%u",GetCurrentProcessId(),++number);
    setup->service={true,GetCurrentProcessId()};
    setup->timing={600,40,3'000,150,3'000,150,30,5'000,3'000};
}

// The service's end of the line. `talk` plays its part of each connection.
class Service final {
    using Talk=void(*)(Service&,int);
    Talk talk_;
    HANDLE thread_=nullptr, pipe_=INVALID_HANDLE_VALUE;
    volatile LONG stop_=0;
    void serve() {
        for(int n=0;!stop_;++n) {
            bool on=ConnectNamedPipe(pipe_,nullptr) || GetLastError()==ERROR_PIPE_CONNECTED;
            BYTE head[12]={};
            if(on && !stop_ && read(head,12)) {
                DWORD size=0;
                CopyMemory(&size,head+8,4);
                if(size<=sizeof(body) && read(body,size)) {
                    length=size;
                    kind=head[4];
                    InterlockedIncrement(&requests);
                    talk_(*this,n);
                }
            }
            DisconnectNamedPipe(pipe_);
        }
    }
    static DWORD WINAPI enter(void* self) {static_cast<Service*>(self)->serve(); return 0;}
public:
    volatile LONG requests=0, hangups=0;
    BYTE kind=0, body[1024]={};
    DWORD length=0;
    explicit Service(Talk talk) : talk_(talk) {
        pipe_=CreateNamedPipeW(setup->pipe,PIPE_ACCESS_DUPLEX|FILE_FLAG_FIRST_PIPE_INSTANCE,
                               PIPE_TYPE_BYTE|PIPE_REJECT_REMOTE_CLIENTS,1,8192,8192,0,nullptr);
        thread_=CreateThread(nullptr,0,enter,this,0,nullptr);
    }
    ~Service() {
        InterlockedExchange(&stop_,1);
        for(;;) {
            HANDLE knock=CreateFileW(setup->pipe,GENERIC_READ|GENERIC_WRITE,0,nullptr,OPEN_EXISTING,0,nullptr);
            if(knock!=INVALID_HANDLE_VALUE) CloseHandle(knock);
            if(WaitForSingleObject(thread_,20)==WAIT_OBJECT_0) break;
        }
        CloseHandle(thread_);
        CloseHandle(pipe_);
    }
    bool read(BYTE* data, DWORD size) {
        DWORD n=0;
        while(size) {
            if(!ReadFile(pipe_,data,size,&n,nullptr) || !n) return false;
            data+=n; size-=n;
        }
        return true;
    }
    void raw(const void* data, DWORD size) {DWORD n=0; WriteFile(pipe_,data,size,&n,nullptr);}
    void say(BYTE what, const void* data=nullptr, DWORD size=0) {
        BYTE out[1100]={'T','1','L','1',what};
        CopyMemory(out+8,&size,4);
        if(size) CopyMemory(out+12,data,size);
        raw(out,12+size);
    }
    void tries(BYTE n) {const BYTE b[2]={n,5}; say(69,b,2);}
    void deny(Why why, PCWSTR sid=L"") {
        BYTE b[300]={BYTE(why)};
        DWORD size=1;
        for(;*sid;++sid) b[size++]=BYTE(*sid);
        say(68,b,size);
        hang();
    }
    // Wait until the tile hangs up.
    void hang() {BYTE b; if(!read(&b,1)) InterlockedIncrement(&hangups);}
    // `rest` follows the SID as it is.
    void grant(PCWSTR sid, const void* rest, DWORD more) {
        BYTE out[1000];
        const WORD units=WORD(wcslen(sid));
        CopyMemory(out,&units,2);
        CopyMemory(out+2,sid,units*2u);
        CopyMemory(out+2+units*2u,rest,more);
        say(67,out,2+units*2u+more);
        hang();
    }
    void grant(const Person& who) {
        BYTE out[500];
        DWORD size=0;
        for(PCWSTR text : {who.domain,who.user,who.password}) {
            WORD units=WORD(wcslen(text));
            CopyMemory(out+size,&units,2);
            CopyMemory(out+size+2,text,units*2u);
            size+=2+units*2u;
        }
        grant(who.sid,out,size);
    }
    // The last request asked for exactly these accounts.
    bool asked(BYTE scope, std::initializer_list<PCWSTR> sids) const {
        if(kind!=32 || body[0]!=scope) return false;
        DWORD at=1;
        for(PCWSTR sid : sids) {
            const DWORD n=DWORD(wcslen(sid));
            if(at+1+n>length || body[at]!=n) return false;
            for(DWORD i=0;i<n;++i) if(body[at+1+i]!=sid[i]) return false;
            at+=1+n;
        }
        return at==length;
    }
};
void good(Service& s, int) {
    s.say(64); s.say(65); s.tries(1); s.say(66); s.say(65);
    Sleep(60);
    s.grant(A);
}
template<const Person& Who> void at_once(Service& s, int) {s.say(64); s.say(65); s.grant(Who);}
void waiting(Service& s, int) {s.say(64); s.say(65); s.hang();}

bool one_user(Screen& s, PCWSTR sid=Me) {
    s.show({sid});
    return true;
}
bool belongs(Screen& s, DWORD i, PCWSTR sid) {
    Ptr<ICredentialProviderCredential2> tile;
    Text text;
    return s.tile[i] && s.tile[i]->QueryInterface(IID_ICredentialProviderCredential2,tile.out())==S_OK
        && tile->GetUserSid(text.put())==S_OK && wcscmp(text.p,sid)==0;
}

bool activation(const Library& dll, const Library& real) {
    CHECK(dll.module && dll.get && dll.can && dll.setup && dll.can()==S_OK);
    // The shipped DLL has no test entry and refuses to run outside Windows'
    // own sign-in screen.
    CHECK(real.module && real.get && real.can && !real.setup);
    Ptr<IClassFactory> factory;
    CHECK(real.get(ClassId,IID_IClassFactory,factory.out())==CLASS_E_CLASSNOTAVAILABLE && !factory);
    for(const Library* one : {&dll,&real})
        CHECK(!GetProcAddress(one->module,"DllRegisterServer") && !GetProcAddress(one->module,"DllInstall"));

    reset();
    setup->allowed=false;
    CHECK(dll.get(ClassId,IID_IClassFactory,factory.out())==CLASS_E_CLASSNOTAVAILABLE && !factory);
    setup->allowed=true;
    CHECK(dll.get(GUID{},IID_IClassFactory,factory.out())==CLASS_E_CLASSNOTAVAILABLE && !factory);
    CHECK(dll.get(ClassId,IID_IClassFactory,factory.out())==S_OK && factory && dll.can()==S_FALSE);
    Ptr<ICredentialProvider> provider;
    CHECK(factory->CreateInstance(factory.get(),IID_ICredentialProvider,provider.out())==CLASS_E_NOAGGREGATION);
    CHECK(factory->CreateInstance(nullptr,IID_ICredentialProvider,provider.out())==S_OK);
    Ptr<IUnknown> none;
    CHECK(provider->QueryInterface(IID_ICredentialProviderFilter,none.out())==E_NOINTERFACE && !none);
    CHECK(provider->SetSerialization(nullptr)==E_NOTIMPL);
    for(auto other : {CPUS_CREDUI,CPUS_CHANGE_PASSWORD,CPUS_PLAP,CPUS_INVALID}) {
        CHECK(provider->SetUsageScenario(other,0)==E_NOTIMPL);
        DWORD count=9, chosen=0;
        BOOL automatic=TRUE;
        CHECK(provider->GetCredentialCount(&count,&chosen,&automatic)==S_OK && !count && !automatic);
    }
    // Such a screen never ends in a sign-in, so it must not look like a crash.
    CHECK(setup->unused==4 && !setup->used);
    provider.reset();
    factory.reset();
    CHECK(dll.can()==S_OK);
    puts("PASS  loading, refused outside the sign-in screen, no filter, no other use");
    return true;
}
bool accounts(const Library& dll) {
    reset();
    {
        Screen s;
        CHECK(s.open(dll) && s.tiles(0));
        for(PCWSTR sid : {Other,L"",static_cast<PCWSTR>(nullptr)}) {
            one_user(s,sid);
            CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(0));
            CHECK(FAILED(s.provider->GetCredentialAt(0,s.tile[0].put())) && !s.tile[0]);
        }
        s.show({Other,Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(1));
        CHECK(FAILED(s.provider->GetCredentialAt(1,s.tile[0].put())) && !s.tile[0]);
        CHECK(FAILED(s.list->SetUserArray(nullptr)) && s.tiles(0));
        s.close();
        CHECK(s.released() && setup->used==1 && !setup->unused);
    }
    {
        listed({});
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.tiles(0));
        s.close();
        CHECK(s.released());
    }
    {   // A tile for each person who is on the screen and in the list, in the
        // screen's order. Another order or a shorter list keeps the same tiles.
        listed({Third,Me,Other});
        Screen s;
        s.show({Me,L"S-1-5-21-1-2-3-1009",Third,Me,L"",Other,Other});
        CHECK(s.open(dll) && s.tiles(3) && s.build() && belongs(s,0,Me) && belongs(s,1,Third) && belongs(s,2,Other));
        const auto me=s.tile[0].get(), third=s.tile[1].get(), other=s.tile[2].get();
        s.show({Other,Third,Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(3) && s.build());
        CHECK(s.tile[0].get()==other && s.tile[1].get()==third && s.tile[2].get()==me);
        s.show({Me,Other});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(2));
        Ptr<ICredentialProviderCredential> none;
        CHECK(FAILED(s.provider->GetCredentialAt(2,none.put())) && !none);
        CHECK(s.provider->GetCredentialAt(1,none.put())==S_OK && none.get()==other);
        none.reset();
        s.close();
        CHECK(s.released());
    }
    {   // Never more than five, whatever the screen shows.
        static const PCWSTR many[]={L"S-1-5-1",L"S-1-5-2",L"S-1-5-3",L"S-1-5-4",L"S-1-5-5",L"S-1-5-6"};
        listed({many[0],many[1],many[2],many[3],many[4],many[5]});
        CHECK(setup->accounts.count==5);
        Screen s;
        s.show({many[5],many[4],many[3],many[2],many[1],many[0]});
        CHECK(s.open(dll) && s.tiles(5) && s.build() && belongs(s,0,many[4]) && belongs(s,4,many[0]));
        s.close();
        CHECK(s.released());
    }
    {   // Nothing but a SID is one.
        wchar_t text[190]=L"S-1-";
        for(int i=4;i<185;++i) text[i]=L'1';
        Account a;
        CHECK(a.set(text,184) && wcslen(a.sid)==184 && !a.set(text,185) && !a);
        for(PCWSTR bad : {L"",L"S-1-",L"s-1-5",L"someone",L"S-1-5 ",L"S-1-5\n",L"S-1-5\u0661",L"S-2-5-1"}) CHECK(!a.set(bad,wcslen(bad)) && !a);
        CHECK(!a.set(L"S-1-5\0" L"1",7) && a.set(L"S-1-5-18",8) && a==account(L"S-1-5-18") && !(a==account(L"S-1-5-1")));
    }
    puts("PASS  a tile for each stored account on the screen, never the default choice");
    return true;
}
bool fields(const Library& dll) {
    reset();
    Service service(waiting);
    Screen s;
    one_user(s);
    CHECK(s.open(dll) && s.tiles(1) && s.select());
    DWORD count=0;
    CHECK(s.provider->GetFieldDescriptorCount(&count)==S_OK && count==FieldCount);
    for(DWORD i=0;i<count;++i) {
        CREDENTIAL_PROVIDER_FIELD_DESCRIPTOR* field=nullptr;
        CHECK(s.provider->GetFieldDescriptorAt(i,&field)==S_OK && field && field->dwFieldID==i && *field->pszLabel);
        // Nothing to type in: the tile can never collect a password.
        CHECK(field->cpft!=CPFT_EDIT_TEXT && field->cpft!=CPFT_PASSWORD_TEXT && field->cpft!=CPFT_SUBMIT_BUTTON);
        CoTaskMemFree(field->pszLabel);
        CoTaskMemFree(field);
        CHECK(s.tile[0]->SetStringValue(i,L"text")==E_NOTIMPL);
    }
    CREDENTIAL_PROVIDER_FIELD_DESCRIPTOR* none=nullptr;
    CHECK(FAILED(s.provider->GetFieldDescriptorAt(count,&none)) && !none);
    HBITMAP image=nullptr;
    BITMAP info={};
    CHECK(s.tile[0]->GetBitmapValue(Logo,&image)==S_OK && GetObjectW(image,sizeof(info),&info) && info.bmWidth==128);
    CHECK(DeleteObject(image));
    Ptr<ICredentialProviderCredential2> v2;
    Text sid;
    CHECK(s.tile[0]->QueryInterface(IID_ICredentialProviderCredential2,v2.out())==S_OK);
    CHECK(v2->GetUserSid(sid.put())==S_OK && wcscmp(sid.p,Me)==0);
    CHECK(s.waits_for(L"Touch the sensor") && s.fields[0].action==CPFS_HIDDEN && s.empty());
    v2.reset();
    s.close();
    CHECK(s.released());
    puts("PASS  fields, picture, account, no input");
    return true;
}
bool sign_in(const Library& dll) {
    for(auto scenario : {CPUS_LOGON,CPUS_UNLOCK_WORKSTATION}) {
        reset();
        Service service(good);
        Screen s;
        one_user(s);
        CHECK(s.open(dll,scenario) && s.select() && s.empty());
        CHECK(s.waits_for(L"Try again") && s.tiles(1) && !s.changes.changes);
        CHECK(pump([&]{return s.changes.changes==1;}) && s.says(L"Finger recognized"));
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
        CHECK(s.finish(&data));
        CHECK(holds(data,scenario==CPUS_LOGON ? KerbInteractiveLogon : KerbWorkstationUnlockLogon,L"PC",A.user,A.password));
        CoTaskMemFree(data.rgbSerialization);
        // Used once, and gone.
        CHECK(s.empty() && s.tiles(1));
        LPWSTR text=nullptr;
        CREDENTIAL_PROVIDER_STATUS_ICON icon=CPSI_ERROR;
        CHECK(s.tile[0]->ReportResult(0,0,&text,&icon)==S_OK && !text && icon==CPSI_NONE);
        s.close();
        CHECK(s.released() && setup->used==1 && !setup->unused && service.requests==1);
        CHECK(service.asked(scenario==CPUS_LOGON ? 1 : 2,{Me}));
        // The lock screen picture stays for a good finger, and goes for a wrong one.
        CHECK(setup->revealed==1);
    }
    // A Microsoft account is signed in the same way in both scenarios.
    struct Case { void (*talk)(Service&,int); const Person& who; KERB_LOGON_SUBMIT_TYPE unlock; };
    for(const Case& one : {Case{at_once<Online>,Online,KerbInteractiveLogon},Case{at_once<Alike>,Alike,KerbWorkstationUnlockLogon}})
    for(auto scenario : {CPUS_LOGON,CPUS_UNLOCK_WORKSTATION}) {
        reset();
        Service service(one.talk);
        Screen s;
        one_user(s);
        CHECK(s.open(dll,scenario) && s.select() && pump([&]{return s.changes.changes==1;}));
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
        CHECK(s.finish(&data));
        CHECK(holds(data,scenario==CPUS_LOGON ? KerbInteractiveLogon : one.unlock,one.who.domain,one.who.user,one.who.password));
        CoTaskMemFree(data.rgbSerialization);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  a recognized finger signs in once, sealed the way Windows expects");
    return true;
}
bool refusals(const Library& dll) {
    static Why answer;
    struct Case { Why why; PCWSTR heading; bool retry; };
    for(const Case& c : {Case{Why::Unavailable,L"Touch ID is not available",true},
                         Case{Why::PasswordNeeded,L"Use your password once",false},
                         Case{Why::PasswordChanged,L"The stored password is out of date",false},
                         Case{Why::NoTouch,L"No finger was detected",true},
                         Case{Why::NoMatch,L"Finger not recognized",true},
                         Case{Why::NotSetUp,L"Touch ID is not set up",false},
                         Case{Why::Stopped,L"Touch ID stopped",true},
                         Case{Why::NotHere,L"Not on this screen",true}}) {
        reset();
        answer=c.why;
        Service service([](Service& t, int) {t.say(64); t.deny(answer);});
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(c.heading) && *s.fields[0].detail);
        CHECK((s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE)==c.retry && s.empty() && s.tiles(1));
        CHECK(service.requests==1 && !s.changes.changes);
        CHECK(s.tile[0]->CommandLinkClicked(Heading)==E_INVALIDARG);
        CHECK(s.tile[0]->CommandLinkClicked(Action)==S_OK && s.fields[0].action==CPFS_HIDDEN);
        CHECK(pump([&]{return service.requests==2;}) && s.waits_for(c.heading));
        s.close();
        // Nobody touched the sensor, so the lock screen picture stays.
        CHECK(s.released() && !setup->revealed);
    }
    puts("PASS  every refusal has its own words and never signs in");
    return true;
}
bool wrong_fingers(const Library& dll) {
    static volatile LONG turn;
    static BYTE before;
    // Goes on when the test says so, so no state is missed.
    static const auto wait=[](LONG until) {for(int i=0;turn<until && i<200;++i) Sleep(5);};
    reset();
    turn=0;
    before=0;
    {
        Service service([](Service& t, int) {
            if(before) t.tries(before);
            t.say(64); t.say(65);
            for(BYTE n=BYTE(before+1);n<=5;++n) {
                wait(2*n-1);
                t.tries(n); t.say(66);
                if(n==5) return t.deny(Why::PasswordNeeded);
                wait(2*n);
                t.say(65);
            }
        });
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Touch the sensor"));
        CHECK(!wcsstr(s.fields[0].detail,L"failed") && !setup->revealed);
        const PCWSTR counts[]={L"1 failed try, 4 left. ",L"2 failed tries, 3 left. ",L"3 failed tries, 2 left. ",L"4 failed tries, 1 left. "};
        for(int n=1;n<=4;++n) {
            InterlockedIncrement(&turn);
            CHECK(s.waits_for(L"Not recognized") && wcsstr(s.fields[0].detail,counts[n-1])==s.fields[0].detail);
            CHECK(pump([&]{return setup->revealed==n;}));
            InterlockedIncrement(&turn);
            CHECK(s.waits_for(L"Try again") && wcsstr(s.fields[0].detail,counts[n-1])==s.fields[0].detail);
        }
        InterlockedIncrement(&turn);
        CHECK(s.waits_for(L"Use your password once") && wcsstr(s.fields[0].detail,L"5 failed tries. Sign in")==s.fields[0].detail);
        CHECK(pump([&]{return setup->revealed==5;}) && s.fields[0].action==CPFS_HIDDEN && s.empty());
        s.close();
        CHECK(s.released());
        // The next check goes on counting, and shows it before the first touch.
        turn=0;
        before=3;
        setup->revealed=0;
        Screen again;
        one_user(again);
        CHECK(again.open(dll) && again.select() && again.waits_for(L"Touch the sensor"));
        CHECK(wcsstr(again.fields[0].detail,counts[2])==again.fields[0].detail && !setup->revealed);
        Text text;
        CHECK(again.tile[0]->GetStringValue(Detail,text.put())==S_OK && wcscmp(text.p,again.fields[0].detail)==0);
        InterlockedExchange(&turn,99);
        CHECK(again.waits_for(L"Use your password once"));
        again.close();
        CHECK(again.released());
    }
    {   // An unfinished sign-in also needs the password. That is no failed try.
        reset();
        Service service([](Service& t, int) {t.tries(2); t.deny(Why::PasswordNeeded);});
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Use your password once"));
        CHECK(!wcsstr(s.fields[0].detail,L"failed") && !setup->revealed);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  a wrong finger shows the tile, and how many tries failed and are left");
    return true;
}
// When only the password helps, the tile makes room for it.
bool making_room(const Library& dll) {
    static Why answer;
    static volatile LONG go;
    const auto denies=[](Service& t, int) {t.say(64); while(!go) Sleep(5); t.deny(answer);};
    constexpr PCWSTR heading=L"Use your password once";
    const auto open=[&](Screen& s) {
        reset();
        setup->timing.aside=200;
        go=1;
        answer=Why::PasswordNeeded;
        return one_user(s) && s.open(dll);
    };
    {
        Screen s;
        CHECK(open(s));
        Service service(denies);
        CHECK(s.select() && s.waits_for(heading) && s.tiles(1) && !s.changes.changes);
        CHECK(pump([&]{return s.changes.changes==1;}) && s.tiles(0));
        s.leave();
        pump([]{return false;},400);
        CHECK(s.changes.changes==1 && s.tiles(0) && service.requests==1);
        CHECK(s.provider->UnAdvise()==S_OK && s.tiles(1));
        s.close();
        CHECK(s.released());
        // The next sign-in screen has it again.
        Screen next;
        one_user(next);
        CHECK(next.open(dll) && next.tiles(1));
        next.close();
        CHECK(next.released());
    }
    {   // Someone who chose another way in time is not disturbed.
        Screen s;
        CHECK(open(s));
        Service service(denies);
        CHECK(s.select() && s.waits_for(heading));
        s.leave();
        pump([]{return false;},500);
        CHECK(!s.changes.changes && s.tiles(1));
        // Nor if the answer comes only after that.
        setup->timing.leave=5'000;
        go=0;
        CHECK(s.select() && pump([&]{return service.requests==2;}));
        s.leave();
        go=1;
        CHECK(pump([&]{return service.hangups==2;}));
        pump([]{return false;},500);
        CHECK(!s.changes.changes && s.tiles(1));
        // Back on the tile it works as before.
        CHECK(s.select() && pump([&]{return s.changes.changes==1;}) && s.tiles(0));
        s.close();
        CHECK(s.released());
    }
    for(Why why : {Why::Unavailable,Why::PasswordChanged,Why::NoTouch,Why::NoMatch,Why::NotSetUp,Why::Stopped}) {
        Screen s;
        CHECK(open(s));
        answer=why;
        Service service(denies);
        CHECK(s.select() && pump([&]{return service.hangups==1;}));
        pump([]{return false;},400);
        CHECK(!s.changes.changes && s.tiles(1));
        s.close();
        CHECK(s.released());
    }
    puts("PASS  makes room for the password when only that helps, never for someone typing");
    return true;
}
bool readiness(const Library& dll) {
    {
        reset();
        Service service([](Service& t, int n) {if(n<3) t.deny(Why::NotReady); else good(t,n);});
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && pump([&]{return s.changes.changes==1;}));
        CHECK(service.requests==4);
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
        CHECK(s.finish(&data));
        CoTaskMemFree(data.rgbSerialization);
        s.close();
        CHECK(s.released());
    }
    for(int way=0;way<4;++way) {
        reset();
        Service service([](Service& t, int) {t.deny(Why::NotReady);});
        if(way==1) setup->service.pid=0;
        if(way==2) setup->service.installed=false;
        if(way==3) setup->service.pid=GetCurrentProcessId()+1;
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Touch ID is not available") && s.empty());
        // An imposter on the service's channel is never even asked.
        CHECK(way==0 ? service.requests>1 : service.requests==0);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  waits for a starting service, gives up in time, ignores an imposter");
    return true;
}
bool damage(const Library& dll) {
    using Talk=void(*)(Service&,int);
    const Talk ways[]={
        [](Service& t, int) {t.raw("X1L1\x43\0\0\0\0\0\0\0",12); t.hang();},
        [](Service& t, int) {t.raw("T1L1\x40\1\0\0\0\0\0\0",12); t.hang();},
        [](Service& t, int) {t.raw("T1L1\x43\0\0\0\xff\xff\xff\x7f",12); t.hang();},
        [](Service& t, int) {t.raw("T1L1\x43\0\0\0\x08\0\0\0\1\0",14);},
        [](Service& t, int) {t.say(99); t.hang();},
        [](Service& t, int) {t.say(68); t.hang();},
        [](Service& t, int) {t.say(68,"\0",1); t.hang();},
        [](Service& t, int) {t.say(68,"\x0a",1); t.hang();},
        [](Service& t, int) {t.say(68,"\3S-1-",5); t.hang();},
        [](Service& t, int) {t.say(68,"\3S-1-5\0" "1",8); t.hang();},
        [](Service& t, int) {BYTE long_one[186]={3,'S','-','1','-'}; FillMemory(long_one+5,181,'1'); t.say(68,long_one,186); t.hang();},
        [](Service& t, int) {t.say(64);},
        // Even if a good password follows.
        [](Service& t, int) {t.say(69,"\1",1); t.grant(A);},
        [](Service& t, int) {t.say(69,"\1\5\5",3); t.grant(A);},
        [](Service& t, int) {t.say(67); t.hang();},
        [](Service& t, int) {t.grant(Me,"\1\0P\0\1\0u\0\xff\xffp\0",12);},
        [](Service& t, int) {t.grant(Me,"\1\0P\0\1\0u\0\0\0",10);},
        [](Service& t, int) {t.grant(Me,"\1\0P\0\1\0u\0\1\0p\0x",13);},
        [](Service& t, int) {t.grant(Me,"\0\0\1\0u\0\2\0p\0\0\0",12);},
        // It has to say whose it is.
        [](Service& t, int) {t.say(67,"\1\0P\0\1\0u\0\1\0p\0",12); t.hang();},
        [](Service& t, int) {t.grant(L"","\1\0P\0\1\0u\0\1\0p\0",12);},
        [](Service& t, int) {t.grant(L"me","\1\0P\0\1\0u\0\1\0p\0",12);},
    };
    for(Talk talk : ways) {
        reset();
        Service service(talk);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select());
        CHECK(pump([&]{return s.says(L"Touch ID is not available") || s.changes.changes;}));
        if(s.changes.changes) {
            // A damaged password is only noticed when it is packed.
            CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
            CHECK(!s.finish(&data) && !data.cbSerialization && !data.rgbSerialization);
            CHECK(s.says(L"Touch ID is not available"));
        }
        CHECK(s.empty() && s.tiles(1));
        s.close();
        CHECK(s.released());
    }
    puts("PASS  damaged and incomplete messages never sign in");
    return true;
}
bool leaving(const Library& dll) {
    {   // Leaving the tile hangs up, so the service gives the sensor back.
        reset();
        Service service(waiting);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Touch the sensor"));
        s.leave();
        CHECK(!service.hangups && pump([&]{return service.hangups==1;}));
        CHECK(s.select() && pump([&]{return service.requests==2;}));
        s.close();
        CHECK(s.released() && pump([&]{return service.hangups==2;}));
    }
    {   // Windows rebuilding its list is not leaving.
        reset();
        Service service(waiting);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Touch the sensor"));
        for(int i=0;i<3;++i) {s.leave(); CHECK(s.select());}
        pump([]{return false;},400);
        CHECK(service.requests==1 && !service.hangups);
        s.close();
        CHECK(s.released());
    }
    {   // A password that arrives after the tile was left is not used.
        reset();
        Service service([](Service& t, int) {t.say(65); Sleep(350); t.grant(A);});
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(L"Touch the sensor"));
        s.leave();
        pump([]{return false;},600);
        CHECK(!s.changes.changes && s.tiles(1));
        s.close();
        CHECK(s.released());
    }
    {   // A password Windows does not pick up is wiped.
        reset();
        setup->timing.expire=400;
        setup->timing.aside=100;
        Service service(good);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && pump([&]{return s.changes.changes==1;}) && s.tiles(1,0));
        CHECK(s.waits_for(L"Touch ID is not available") && s.tiles(1) && s.empty());
        // Only the wrong finger before it took the lock screen picture away.
        CHECK(setup->revealed==1);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  leaving stops the check, late and unused passwords are dropped");
    return true;
}
// After a check for nobody, the next one starts when someone is back.
bool coming_back(const Library& dll) {
    static Why answer;
    constexpr PCWSTR how=L"Press a key";
    const auto denies=[](Service& t, int) {t.say(64); t.deny(answer);};
    for(Why why : {Why::NoTouch,Why::Stopped}) {
        reset();
        answer=why;
        Service service(denies);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && s.waits_for(why==Why::NoTouch ? L"No finger was detected" : L"Touch ID stopped"));
        CHECK(s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE);
        // The Touch Bar coming back looks like a key, but is nobody.
        CHECK(!wcsstr(s.fields[0].detail,how));
        ++setup->input;
        CHECK(pump([&]{return wcsstr(s.fields[0].detail,how)!=nullptr;}));
        pump([]{return false;},300);
        CHECK(service.requests==1);
        // Five times at most, or something that never rests would go on forever.
        for(int n=2;n<=6;++n) {
            ++setup->input;
            CHECK(pump([&]{return service.requests==n;}) && pump([&]{return s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE;}));
            pump([]{return false;},300);
            CHECK(service.requests==n && (wcsstr(s.fields[0].detail,how)!=nullptr)==(n<6));
        }
        CHECK(!wcsstr(s.fields[0].detail,how));
        ++setup->input;
        pump([]{return false;},300);
        CHECK(service.requests==6);
        // The link always works, and allows it again.
        CHECK(s.tile[0]->CommandLinkClicked(Action)==S_OK && pump([&]{return service.requests==7;}));
        // Whoever left the tile wants to sign in another way, also if that was
        // right after the check.
        if(why==Why::NoTouch) CHECK(pump([&]{return wcsstr(s.fields[0].detail,how)!=nullptr;}));
        else CHECK(pump([&]{return s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE;}) && !wcsstr(s.fields[0].detail,how));
        s.leave();
        for(int i=0;i<4;++i) {++setup->input; pump([]{return false;},100);}
        CHECK(service.requests==7);
        s.close();
        CHECK(s.released());
    }
    {   // They chose another tile just before the check ended, and type there.
        static volatile LONG left;
        reset();
        setup->timing.leave=2'000;
        left=0;
        Service service([](Service& t, int) {
            t.say(64);
            while(!left) Sleep(5);
            t.deny(Why::NoTouch);
        });
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && pump([&]{return service.requests==1;}));
        s.leave();
        left=1;
        CHECK(pump([&]{return service.hangups==1;}));
        for(int i=0;i<4;++i) {++setup->input; pump([]{return false;},100);}
        CHECK(service.requests==1);
        s.close();
        CHECK(s.released());
    }
    for(Why why : {Why::NoMatch,Why::Unavailable,Why::PasswordNeeded,Why::PasswordChanged,Why::NotSetUp}) {
        reset();
        answer=why;
        Service service(denies);
        Screen s;
        one_user(s);
        CHECK(s.open(dll) && s.select() && pump([&]{return service.hangups==1;}));
        pump([]{return false;},300);
        ++setup->input;
        pump([]{return false;},300);
        CHECK(service.requests==1 && !wcsstr(s.fields[0].detail,how));
        s.close();
        CHECK(s.released());
    }
    puts("PASS  starts again when someone is back, never for other reasons or without end");
    return true;
}
// One layer below the tile: a check that was given up keeps nothing.
bool given_up(const Library&) {
    enum { AnsweredTooLate, NobodyCame, Cancelled, StillWaiting };
    for(int way=AnsweredTooLate;way<=StillWaiting;++way) {
        reset();
        setup->timing.expire=way==Cancelled ? 30'000 : 100;
        *T1TestSetup()=*setup;
        Service service(way==StillWaiting ? waiting : [](Service& t, int) {t.grant(A);});
        // Without a window, everything arrives after the cancel.
        HWND window=way==AnsweredTooLate ? nullptr : CreateWindowExW(0,L"STATIC",nullptr,0,0,0,0,0,HWND_MESSAGE,nullptr,nullptr,nullptr);
        Attempt* attempt=Attempt::start(window,WM_APP,Scope::Everyone,setup->accounts);
        CHECK(attempt && (way==AnsweredTooLate || window));
        const Phase last=way==AnsweredTooLate ? Phase::Preparing : way==StillWaiting ? Phase::Touch : Phase::Granted;
        if(way==Cancelled || way==StillWaiting) {
            CHECK(pump([&]{return attempt->news().phase==last;}));
            attempt->cancel();
        }
        CHECK(pump([&]{return attempt->refs==1;}) && attempt->news().phase==last);
        Secret password;
        CHECK(!attempt->take(password) && !password);
        attempt->release();
        if(window) DestroyWindow(window);
        CHECK(!objects && pump([&]{return service.hangups==1;}));
    }
    puts("PASS  a check that was given up reports nothing and keeps no password");
    return true;
}
bool report(const Library& dll) {
    reset();
    setup->timing.aside=100;
    Service service([](Service& t, int n) {if(n==0) good(t,n);});
    Screen s;
    one_user(s);
    CHECK(s.open(dll) && s.select() && pump([&]{return s.changes.changes==1;}));
    CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
    CHECK(s.finish(&data));
    CoTaskMemFree(data.rgbSerialization);
    LPWSTR text=nullptr;
    CREDENTIAL_PROVIDER_STATUS_ICON icon=CPSI_NONE;
    CHECK(s.tile[0]->ReportResult(NTSTATUS(0xc000006d),NTSTATUS(0xc000006a),&text,&icon)==S_OK && text && *text && icon==CPSI_ERROR);
    CoTaskMemFree(text);
    CHECK(s.says(L"Use your password once") && s.empty());
    CHECK(pump([&]{return service.requests==2;}) && service.kind==33);
    const DWORD expected[2]={0xc000006d,0xc000006a};
    CHECK(memcmp(service.body,expected,8)==0 && service.length==8+wcslen(Me));
    for(DWORD i=8;i<service.length;++i) CHECK(service.body[i]==Me[i-8]);
    // There is nobody to make room for, so it stays and can be read.
    pump([]{return false;},300);
    CHECK(s.changes.changes==1 && s.tiles(1) && s.says(L"Use your password once"));
    s.close();
    CHECK(s.released());
    puts("PASS  a password Windows refuses is reported to the service");
    return true;
}
// Two people, one check. It belongs to no tile.
bool one_check(const Library& dll) {
    static volatile LONG go;
    const auto open=[&](Screen& s, CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario=CPUS_LOGON) {
        reset();
        go=0;
        listed({Other,Third,Me});
        s.show({Me,Other});
        return s.open(dll,scenario) && s.build();
    };
    {
        Screen s;
        CHECK(open(s));
        Service service([](Service& t, int) {t.say(65); for(int i=0;!go && i<1000;++i) Sleep(5); t.say(66); t.hang();});
        CHECK(s.tiles(2) && s.select(0) && s.waits_for(L"Touch the sensor"));
        CHECK(service.asked(1,{Me,Other}) && !s.fields[1].updates);
        // The other tile going away changes nothing.
        CHECK(s.tile[1]->SetDeselected()==S_OK && s.tile[1]->UnAdvise()==S_OK);
        pump([]{return false;},400);
        CHECK(!service.hangups && s.tile[1]->Advise(&s.fields[1])==S_OK);
        // Nor does choosing it. It says at once how far the check is.
        CHECK(s.select(1) && s.says(L"Touch the sensor",1));
        // Whichever of the two Windows tells first.
        const unsigned before=s.fields[1].updates;
        BOOL now=TRUE;
        CHECK(s.tile[0]->SetSelected(&now)==S_OK && !now && s.tile[1]->SetDeselected()==S_OK);
        s.selected=0;
        pump([]{return false;},400);
        CHECK(service.requests==1 && !service.hangups);
        InterlockedExchange(&go,1);
        CHECK(s.waits_for(L"Not recognized",0) && s.says(L"Touch the sensor",1) && s.fields[1].updates==before);
        // Leaving both ends it, long before the tile gives up on a silent service.
        CHECK(s.tile[0]->SetDeselected()==S_OK && pump([&]{return service.hangups==1;},1'500));
        s.selected=Screen::Nobody;
        s.close();
        CHECK(s.released() && !s.changes.changes);
    }
    {   // On a screen for one session, the service hears that.
        Screen s;
        CHECK(open(s,CPUS_UNLOCK_WORKSTATION));
        Service service(waiting);
        CHECK(s.select(1) && s.waits_for(L"Touch the sensor",1) && service.asked(2,{Me,Other}));
        s.close();
        CHECK(s.released());
    }
    {   // Other people on the screen need a new check, another order does not.
        Screen s;
        CHECK(open(s));
        Service service(waiting);
        CHECK(s.select(0) && s.waits_for(L"Touch the sensor"));
        s.show({Other,Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK);
        pump([]{return false;},200);
        CHECK(service.requests==1 && !service.hangups);
        s.show({Other,Third,Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK);
        CHECK(pump([&]{return service.requests==2;}) && s.waits_for(L"Touch the sensor"));
        CHECK(service.hangups==1 && service.asked(1,{Other,Third,Me}));
        s.show({});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(0) && pump([&]{return service.hangups==2;}));
        pump([]{return false;},200);
        CHECK(service.requests==2);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  one check for all tiles, the selected one shows it");
    return true;
}
// The finger decides whose tile signs in, whichever is selected.
bool two_fingers(const Library& dll) {
    static const Person* whose;
    const auto grants=[](Service& t, int) {t.say(64); t.say(65); t.grant(*whose);};
    const auto open=[&](Screen& s, const Person& finger) {
        reset();
        whose=&finger;
        listed({Me,Other});
        s.show({Me,Other});
        return s.open(dll) && s.build();
    };
    constexpr PCWSTR choose=L"choose your own name";
    CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
    for(DWORD finger : {0u,1u}) for(DWORD chosen : {0u,1u}) {
        enum { ByItself, NeverSelected, NameChosen };
        for(int way=ByItself;way<=NameChosen;++way) {
            const Person& person=finger ? B : A;
            Screen s;
            CHECK(open(s,person));
            Service service(grants);
            CHECK(s.select(chosen) && pump([&]{return s.changes.changes==1;}) && s.tiles(2,finger));
            CHECK(s.says(L"Finger recognized",chosen) && (wcsstr(s.fields[chosen].detail,choose)!=nullptr)==(finger!=chosen));
            CHECK(s.empty(1-finger));
            if(way==ByItself) CHECK(s.finish(&data,finger));
            if(way==NeverSelected) {
                s.leave();
                CHECK(s.build() && s.empty(1-finger) && s.submit(&data,finger));
            }
            if(way==NameChosen) {
                // Windows only shows the list again, with the same name.
                s.leave();
                CHECK(s.select(chosen,finger==chosen) && s.says(L"Finger recognized",chosen));
                CHECK(s.select(1-finger) && wcsstr(s.fields[1-finger].detail,choose) && s.empty(1-finger));
                CHECK(s.select(finger,true) && !wcsstr(s.fields[finger].detail,choose) && s.submit(&data,finger));
            }
            CHECK(holds(data,KerbInteractiveLogon,L"PC",person.user,person.password));
            CoTaskMemFree(data.rgbSerialization);
            CHECK(s.empty(0) && s.empty(1) && s.tiles(2) && service.requests==1 && s.changes.changes==1);
            s.close();
            CHECK(s.released() && !setup->revealed);
        }
    }
    {   // Not used: there is more time than for the selected name, and somebody
        // behind the lock screen picture gets to read what to do.
        Screen s;
        CHECK(open(s,B));
        setup->timing.expire=100;
        setup->timing.aside=200;
        setup->timing.elsewhere=700;
        Service service(grants);
        CHECK(s.select(0) && pump([&]{return s.changes.changes==1;}) && !setup->revealed);
        CHECK(pump([&]{return setup->revealed==1;}) && s.tiles(2,1));
        CHECK(s.waits_for(L"Use your password once") && s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE);
        CHECK(wcsstr(s.fields[0].detail,L"Choose your own name") && s.tiles(2) && s.empty(0) && s.empty(1) && s.changes.changes==1);
        s.close();
        CHECK(s.released() && setup->revealed==1);
    }
    {   // Another order while it waits. Then its owner is gone.
        Screen s;
        CHECK(open(s,B));
        Service service(grants);
        CHECK(s.select(0) && pump([&]{return s.changes.changes==1;}) && s.tiles(2,1));
        s.show({Other,Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(2,0));
        s.show({Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(1) && s.says(L"Not on this screen"));
        CHECK(s.empty(0) && s.empty(1));
        s.show({Me,Other});
        CHECK(s.list->SetUserArray(&s.users)==S_OK && s.tiles(2));
        s.leave();
        CHECK(s.build() && s.empty(0) && s.empty(1));
        s.close();
        CHECK(s.released());
    }
    {   // A sign-in for somebody without a tile here is never used.
        Screen s;
        CHECK(open(s,B));
        s.show({Me});
        CHECK(s.list->SetUserArray(&s.users)==S_OK);
        s.leave();
        Service service(grants);
        CHECK(s.select(0) && s.waits_for(L"Not on this screen") && service.asked(1,{Me}));
        CHECK(s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE && s.tiles(1) && s.empty() && !s.changes.changes);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  the finger decides who signs in, and nobody gets the other's password");
    return true;
}
// What concerns one person leaves the other's tile alone.
bool one_refused(const Library& dll) {
    static Why answer;
    static PCWSTR whose;
    static bool grants;
    const auto talk=[](Service& t, int) {if(grants) t.grant(B); else t.deny(answer,whose);};
    const auto open=[&](Screen& s, Why why, PCWSTR sid) {
        reset();
        setup->timing.aside=200;
        answer=why;
        whose=sid;
        grants=false;
        listed({Me,Other});
        s.show({Me,Other});
        return s.open(dll) && s.build();
    };
    constexpr PCWSTR choose=L"Choose your own name";
    for(Why why : {Why::PasswordNeeded,Why::PasswordChanged,Why::NotSetUp}) for(DWORD chosen : {0u,1u}) {
        Screen s;
        CHECK(open(s,why,Other));
        Service service(talk);
        CHECK(s.select(chosen) && pump([&]{return setup->revealed==1;}));
        const bool other=chosen==0;
        CHECK((wcsstr(s.fields[chosen].detail,choose)!=nullptr)==other);
        CHECK((s.fields[chosen].action==CPFS_DISPLAY_IN_SELECTED_TILE)==other);
        // Not everyone who reads this can change it.
        CHECK((wcsstr(s.fields[chosen].detail,L"An administrator can do that.")!=nullptr)==(why!=Why::PasswordNeeded));
        if(why!=Why::PasswordNeeded) {
            pump([]{return false;},400);
            CHECK(!s.changes.changes && s.tiles(2));
        } else {
            CHECK(!s.changes.changes && pump([&]{return s.changes.changes==1;}) && s.tiles(1));
            s.leave();
            CHECK(s.build() && belongs(s,0,Me));
            // That is once enough.
            CHECK(s.select(0) && pump([&]{return setup->revealed==2;}));
            pump([]{return false;},400);
            CHECK(s.changes.changes==1 && s.tiles(1) && service.asked(1,{Me,Other}));
            // The service decides. If it is fine again, so is the tile.
            grants=true;
            CHECK(s.tile[0]->CommandLinkClicked(Action)==S_OK && pump([&]{return s.changes.changes==2;}) && s.tiles(2,1));
            CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
            CHECK(s.finish(&data,1) && holds(data,KerbInteractiveLogon,L"PC",B.user,B.password));
            CoTaskMemFree(data.rgbSerialization);
        }
        s.close();
        CHECK(s.released());
    }
    {   // Too many wrong fingers are everybody's.
        Screen s;
        CHECK(open(s,Why::PasswordNeeded,L""));
        Service service(talk);
        CHECK(s.select(1) && pump([&]{return s.changes.changes==1;}) && s.tiles(0) && !setup->revealed);
        s.close();
        CHECK(s.released());
    }
    {   // Windows refuses the password of the one whose finger it was.
        Screen s;
        CHECK(open(s,Why::PasswordNeeded,Other));
        grants=true;
        Service service(talk);
        CHECK(s.select(0) && pump([&]{return s.changes.changes==1;}));
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
        CHECK(s.finish(&data,1));
        CoTaskMemFree(data.rgbSerialization);
        CHECK(s.tile[1]->ReportResult(NTSTATUS(0xc000006d),0,nullptr,nullptr)==S_OK);
        CHECK(s.says(L"Use your password once",1) && !wcsstr(s.fields[1].detail,choose));
        CHECK(pump([&]{return service.requests==2;}) && service.kind==33 && service.length==8+wcslen(Other));
        for(DWORD i=8;i<service.length;++i) CHECK(service.body[i]==Other[i-8]);
        CHECK(pump([&]{return s.changes.changes==2;}) && s.tiles(1));
        s.leave();
        CHECK(s.build() && belongs(s,0,Me));
        s.close();
        CHECK(s.released());
    }
    {   // It is reported even if the other one's check runs already.
        Screen s;
        CHECK(open(s,Why::PasswordNeeded,Other));
        Service service([](Service& t, int n) {if(n==0) t.grant(B); if(n==1) waiting(t,n);});
        CHECK(s.select(0) && pump([&]{return s.changes.changes==1;}));
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
        CHECK(s.finish(&data,1));
        CoTaskMemFree(data.rgbSerialization);
        CHECK(s.select(0) && s.waits_for(L"Touch the sensor"));
        CHECK(s.tile[1]->ReportResult(NTSTATUS(0xc000006d),0,nullptr,nullptr)==S_OK);
        CHECK(pump([&]{return service.requests==3;}) && service.kind==33 && s.says(L"Use your password once"));
        CHECK(s.fields[0].action==CPFS_DISPLAY_IN_SELECTED_TILE);
        s.close();
        CHECK(s.released());
    }
    puts("PASS  a refusal concerns one person, too many wrong fingers all");
    return true;
}
bool cycles(const Library& dll) {
    reset();
    DWORD before=0, after=0;
    {
        Service service(waiting);
        GetProcessHandleCount(GetCurrentProcess(),&before);
        for(int i=0;i<100;++i) {
            Screen s;
            listed({Me,Other});
            s.show({Me,Other});
            CHECK(s.open(dll) && s.select());
            if(i%3==0) CHECK(s.waits_for(L"Touch the sensor"));
            if(i%2==0) CHECK(s.select(1));
            s.close();
            CHECK(s.released());
        }
        CHECK(pump([&]{return dll.can()==S_OK;}));
        Sleep(100);
        GetProcessHandleCount(GetCurrentProcess(),&after);
    }
    CHECK(after<=before+4);
    CHECK(setup->used==100 && !setup->unused);
    CHECK(FreeLibrary(dll.module) && pump([]{return !GetModuleHandleW(L"T1WinBridgeTileTest.dll");}));
    puts("PASS  100 sign-in screens, nothing left behind, DLL unloads");
    return true;
}

int live(const Library& dll, int count, wchar_t** args) {
    constexpr int First=7;
    const DWORD people=count>First ? DWORD(count-First)/3 : 0;
    if(!dll.setup || !people || people>Accounts::Most || (count-First)%3) return 2;
    const bool unlock=wcscmp(args[4],L"unlock")==0, refuses=wcscmp(args[5],L"refuses")==0;
    if((!unlock && wcscmp(args[4],L"logon")!=0) || (!refuses && wcscmp(args[5],L"accepts")!=0)) return 2;
    const DWORD chosen=wcstoul(args[6],nullptr,10);
    setup=dll.setup();
    reset();
    setup->timing={20'000,100,20'000,1'500,10'000,3'000,200,2'500,20'000};
    lstrcpynW(setup->pipe,args[2],200);
    setup->service.pid=wcstoul(args[3],nullptr,10);
    listed({});
    Screen s;
    for(DWORD i=0;i<people;++i) {
        s.users.users[i].sid=args[First+3*i];
        setup->accounts.add(account(s.users.users[i].sid));
    }
    s.users.count=people;
    if(!s.open(dll,unlock ? CPUS_UNLOCK_WORKSTATION : CPUS_LOGON) || !s.tiles(people) || chosen>=people || !s.select(chosen)) return 2;
    if(!pump([&]{return s.changes.changes || s.fields[chosen].action==CPFS_DISPLAY_IN_SELECTED_TILE
                      || s.says(L"Use your password once",chosen) || s.says(L"The stored password is out of date",chosen)
                      || s.says(L"Touch ID is not set up",chosen);},20'000)) return 3;
    if(!s.changes.changes) {
        printf("%ls\n",s.fields[chosen].heading);
        return 4;
    }
    DWORD tiles=0, who=0;
    BOOL now=FALSE;
    if(s.provider->GetCredentialCount(&tiles,&who,&now)!=S_OK || tiles!=people || who>=people || !now) return 1;
    PCWSTR* const person=const_cast<PCWSTR*>(args)+First+3*who;
    CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data={};
    const bool same=s.finish(&data,who) && belongs(s,who,person[0])
        && holds(data,unlock ? KerbWorkstationUnlockLogon : KerbInteractiveLogon,L"PC",person[1],person[2]);
    CoTaskMemFree(data.rgbSerialization);
    if(same && refuses) s.tile[who]->ReportResult(NTSTATUS(0xc000006d),NTSTATUS(0xc000006a),nullptr,nullptr);
    if(same && !refuses) s.tile[who]->ReportResult(0,0,nullptr,nullptr);
    s.close();
    // The refusal is on its way to the service until then.
    if(!same || !s.released() || !pump([&]{return dll.can()==S_OK;},6'000)) return 1;
    printf("%ls\n",person[0]);
    return 0;
}} // namespace

int wmain(int count, wchar_t** args) {
    if(FAILED(CoInitializeEx(nullptr,COINIT_APARTMENTTHREADED))) return 2;
    const Library dll(L"T1WinBridgeTileTest.dll"), real(L"T1WinBridgeTile.dll");
    if(count>1) return wcscmp(args[1],L"live")==0 ? live(dll,count,args) : 2;
    if(!dll.setup) {fprintf(stderr,"FAIL the test DLL was not found\n"); return 1;}
    setup=dll.setup();
    const bool ok=activation(dll,real) && accounts(dll) && fields(dll) && sign_in(dll) && refusals(dll) && wrong_fingers(dll)
        && making_room(dll) && readiness(dll) && damage(dll) && leaving(dll) && coming_back(dll) && given_up(dll) && report(dll)
        && one_check(dll) && two_fingers(dll) && one_refused(dll) && cycles(dll);
    CoUninitialize();
    if(ok) printf("PASS  %u tile checks, simulated only\n",checks);
    return ok ? 0 : 1;
}
