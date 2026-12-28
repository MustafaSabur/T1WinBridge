#include "system.hpp"

namespace t1::sys {
namespace {
constexpr PCWSTR Settings=L"SOFTWARE\\T1WinBridge";
// Kept across restarts, so turning the Mac off and on also counts. The service
// clears it after every sign-in, see service\src\sys.rs.
constexpr PCWSTR Loads=L"TileLoads";
constexpr DWORD MaxLoads=3;

bool is_system() noexcept {
    HANDLE token=nullptr;
    if(!OpenProcessToken(GetCurrentProcess(),TOKEN_QUERY,&token)) return false;
    alignas(TOKEN_USER) BYTE raw[sizeof(TOKEN_USER)+SECURITY_MAX_SID_SIZE]={};
    DWORD size=0;
    BOOL ok=GetTokenInformation(token,TokenUser,raw,sizeof(raw),&size);
    CloseHandle(token);
    return ok && size>=sizeof(TOKEN_USER)
        && IsWellKnownSid(reinterpret_cast<TOKEN_USER*>(raw)->User.Sid,WinLocalSystemSid);
}
// Other Windows programs, such as the administrator prompt, load every sign-in
// tile too. They never end in a sign-in, so they must not count.
bool is_sign_in_screen() noexcept {
    wchar_t own[MAX_PATH]={}, expected[MAX_PATH]={};
    DWORD n=GetModuleFileNameW(nullptr,own,MAX_PATH);
    UINT m=GetSystemDirectoryW(expected,MAX_PATH);
    constexpr wchar_t Name[]=L"\\LogonUI.exe";
    if(!n || n>=MAX_PATH || !m || m+ARRAYSIZE(Name)>MAX_PATH) return false;
    CopyMemory(expected+m,Name,sizeof(Name));
    return CompareStringOrdinal(own,-1,expected,-1,TRUE)==CSTR_EQUAL;
}
bool read_loads(DWORD* value) noexcept {
    DWORD size=sizeof(*value);
    LSTATUS rc=RegGetValueW(HKEY_LOCAL_MACHINE,Settings,Loads,RRF_RT_REG_DWORD,nullptr,value,&size);
    if(rc==ERROR_FILE_NOT_FOUND) {*value=0; return true;}
    return rc==ERROR_SUCCESS;
}
bool write_loads(DWORD value) noexcept {
    HKEY key=nullptr;
    if(RegCreateKeyExW(HKEY_LOCAL_MACHINE,Settings,0,nullptr,REG_OPTION_NON_VOLATILE,KEY_SET_VALUE,
                       nullptr,&key,nullptr)!=ERROR_SUCCESS) return false;
    LSTATUS rc=RegSetValueExW(key,Loads,0,REG_DWORD,reinterpret_cast<const BYTE*>(&value),sizeof(value));
    // On disk before anything can go wrong, or cutting the power would undo it.
    if(rc==ERROR_SUCCESS) rc=RegFlushKey(key);
    RegCloseKey(key);
    return rc==ERROR_SUCCESS;
}
DWORD before=0, counted=0;
bool decide() noexcept {
    // Windows' own password sign-in must stay alone in Safe Mode.
    if(GetSystemMetrics(SM_CLEANBOOT)!=0 || !is_system() || !is_sign_in_screen()) return false;
    if(!read_loads(&before) || before>=MaxLoads || !write_loads(before+1)) return false;
    counted=before+1;
    return true;
}
INIT_ONCE once=INIT_ONCE_STATIC_INIT;
bool decision=false;
BOOL CALLBACK first(PINIT_ONCE,PVOID,PVOID*) noexcept {decision=decide(); return TRUE;}

// Only a thread without windows can change to another desktop.
DWORD WINAPI tap(void* desktop) noexcept {
    if(!SetThreadDesktop(static_cast<HDESK>(desktop))) return 0;
    // Ctrl types nothing, wherever it ends up.
    INPUT keys[2]={};
    for(INPUT& key : keys) {
        key.type=INPUT_KEYBOARD;
        key.ki.wVk=VK_CONTROL;
        key.ki.wScan=0x1d;
    }
    keys[1].ki.dwFlags=KEYEVENTF_KEYUP;
    SendInput(ARRAYSIZE(keys),keys,sizeof(INPUT));
    return 0;
}} // namespace

bool allowed() noexcept {
    return InitOnceExecuteOnce(&once,first,nullptr,nullptr) && decision;
}
void purpose(bool signs_in) noexcept {
    // Runs on the sign-in screen's own thread only.
    static bool once_for_sign_in=false;
    if(!allowed() || once_for_sign_in) return;
    once_for_sign_in=signs_in;
    const DWORD wanted=signs_in ? before+1 : before;
    if(wanted!=counted && write_loads(wanted)) counted=wanted;
}
void accounts(Accounts* out) noexcept {
    *out={};
    // Texts one after the other. An empty one is the end. Two more zeros than
    // Windows is told about, so there is always an end.
    constexpr DWORD Units=Accounts::Most*(Account::Most+1)+1;
    wchar_t text[Units+2]={};
    DWORD size=Units*sizeof(wchar_t);
    if(RegGetValueW(HKEY_LOCAL_MACHINE,Settings,L"Accounts",RRF_RT_REG_MULTI_SZ,nullptr,text,&size)!=ERROR_SUCCESS)
        return;
    for(PCWSTR at=text;*at;) {
        const size_t units=wcslen(at);
        Account who;
        if(who.set(at,units)) out->add(who);
        at+=units+1;
    }
}
Service service() noexcept {
    Service out={false,0};
    SC_HANDLE manager=OpenSCManagerW(nullptr,nullptr,SC_MANAGER_CONNECT);
    if(!manager) return out;
    if(SC_HANDLE handle=OpenServiceW(manager,L"T1WinBridge",SERVICE_QUERY_STATUS)) {
        out.installed=true;
        SERVICE_STATUS_PROCESS status={};
        DWORD needed=0;
        if(QueryServiceStatusEx(handle,SC_STATUS_PROCESS_INFO,reinterpret_cast<BYTE*>(&status),
                                sizeof(status),&needed)
           && status.dwCurrentState==SERVICE_RUNNING) out.pid=status.dwProcessId;
        CloseServiceHandle(handle);
    }
    CloseServiceHandle(manager);
    return out;
}
PCWSTR pipe() noexcept {return L"\\\\.\\pipe\\T1WinBridge.SignIn";}
DWORD last_input() noexcept {
    LASTINPUTINFO info={sizeof(info),0};
    return GetLastInputInfo(&info) ? info.dwTime : 0;
}
void reveal() noexcept {
    // With sticky keys on, a lone Ctrl would change the next key someone types.
    STICKYKEYS sticky={sizeof(sticky),0};
    if(SystemParametersInfoW(SPI_GETSTICKYKEYS,sizeof(sticky),&sticky,0) && (sticky.dwFlags&SKF_STICKYKEYSON)) return;
    // The picture belongs to another program on another desktop, where keys sent
    // from this thread never arrive. On the sign-in desktop it is gone already.
    HDESK shown=OpenInputDesktop(0,FALSE,GENERIC_READ|GENERIC_WRITE|GENERIC_EXECUTE);
    if(!shown) return;
    wchar_t name[64]={};
    DWORD size=0;
    HANDLE thread=nullptr;
    if(GetUserObjectInformationW(shown,UOI_NAME,name,sizeof(name)-sizeof(*name),&size)
       && CompareStringOrdinal(name,-1,L"Winlogon",-1,TRUE)!=CSTR_EQUAL)
        thread=CreateThread(nullptr,0,tap,shown,0,nullptr);
    if(thread && WaitForSingleObject(thread,1000)!=WAIT_OBJECT_0) {
        // Never unload code that is still running, or close what it uses.
        HMODULE self=nullptr;
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS|GET_MODULE_HANDLE_EX_FLAG_PIN,
                           reinterpret_cast<PCWSTR>(&tap),&self);
    } else CloseDesktop(shown);
    if(thread) CloseHandle(thread);
}
const Timing& timing() noexcept {
    static constexpr Timing normal={120'000,250,120'000,1'500,10'000,3'000,200,2'500,20'000};
    return normal;
}
} // namespace t1::sys
