// Plays the Windows sign-in screen: the callbacks it offers, and the order in
// which it calls the tile. One thread with a message loop, like the real one.
#pragma once
#include "../native/attempt.hpp"
#include "simulated.hpp"
#include <initializer_list>
#include <ntsecapi.h>
#include <stdio.h>
#include <wincred.h>

namespace host {
using namespace t1;

template<class T, const IID* Id> class Callback : public T {
    volatile LONG refs_=1;
public:
    Callback()=default;
    Callback(const Callback&)=delete;
    Callback& operator=(const Callback&)=delete;
    LONG references() const noexcept {return refs_;}
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID id, void** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(id!=IID_IUnknown && id!=*Id) return E_NOINTERFACE;
        *out=static_cast<T*>(this);
        AddRef();
        return S_OK;
    }
    ULONG STDMETHODCALLTYPE AddRef() override {return InterlockedIncrement(&refs_);}
    ULONG STDMETHODCALLTYPE Release() override {return InterlockedDecrement(&refs_);}
};
class User final : public Callback<ICredentialProviderUser,&IID_ICredentialProviderUser> {
public:
    PCWSTR sid=nullptr;
    HRESULT STDMETHODCALLTYPE GetProviderID(GUID* id) override {*id=Identity_LocalUserProvider; return S_OK;}
    HRESULT STDMETHODCALLTYPE GetSid(LPWSTR* out) override {return copy_text(sid,out);}
    HRESULT STDMETHODCALLTYPE GetStringValue(REFPROPERTYKEY, LPWSTR* s) override {*s=nullptr; return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE GetValue(REFPROPERTYKEY, PROPVARIANT*) override {return E_NOTIMPL;}
};
class UserList final : public Callback<ICredentialProviderUserArray,&IID_ICredentialProviderUserArray> {
public:
    User users[8];
    DWORD count=0;
    HRESULT STDMETHODCALLTYPE SetProviderFilter(REFGUID) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE GetAccountOptions(CREDENTIAL_PROVIDER_ACCOUNT_OPTIONS* o) override {*o=CPAO_NONE; return S_OK;}
    HRESULT STDMETHODCALLTYPE GetCount(DWORD* n) override {*n=count; return S_OK;}
    HRESULT STDMETHODCALLTYPE GetAt(DWORD i, ICredentialProviderUser** out) override {
        *out=nullptr;
        if(i>=count) return E_INVALIDARG;
        *out=&users[i];
        users[i].AddRef();
        return S_OK;
    }
};
class ProviderEvents final : public Callback<ICredentialProviderEvents,&IID_ICredentialProviderEvents> {
public:
    unsigned changes=0;
    DWORD thread=GetCurrentThreadId();
    bool foreign=false;
    HRESULT STDMETHODCALLTYPE CredentialsChanged(UINT_PTR context) override {
        if(context!=77 || GetCurrentThreadId()!=thread) foreign=true;
        ++changes;
        return S_OK;
    }
};
class FieldEvents final : public Callback<ICredentialProviderCredentialEvents,&IID_ICredentialProviderCredentialEvents> {
public:
    wchar_t heading[200]={}, detail[400]={};
    CREDENTIAL_PROVIDER_FIELD_STATE action=CPFS_HIDDEN;
    unsigned updates=0;
    DWORD thread=GetCurrentThreadId();
    bool foreign=false;
    // What the tile says before it tells about changes.
    bool read(ICredentialProviderCredential* tile) {
        Text title, text;
        CREDENTIAL_PROVIDER_FIELD_INTERACTIVE_STATE interaction=CPFIS_NONE;
        if(tile->GetStringValue(Heading,title.put())!=S_OK || tile->GetStringValue(Detail,text.put())!=S_OK
           || tile->GetFieldState(Action,&action,&interaction)!=S_OK) return false;
        lstrcpynW(heading,title.p,200);
        lstrcpynW(detail,text.p,400);
        return true;
    }
    HRESULT STDMETHODCALLTYPE SetFieldString(ICredentialProviderCredential*, DWORD id, PCWSTR value) override {
        if(GetCurrentThreadId()!=thread) foreign=true;
        ++updates;
        if(id==Heading) lstrcpynW(heading,value,200);
        if(id==Detail) lstrcpynW(detail,value,400);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetFieldState(ICredentialProviderCredential*, DWORD id, CREDENTIAL_PROVIDER_FIELD_STATE s) override {
        if(id==Action) action=s;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetFieldInteractiveState(ICredentialProviderCredential*, DWORD, CREDENTIAL_PROVIDER_FIELD_INTERACTIVE_STATE) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetFieldCheckbox(ICredentialProviderCredential*, DWORD, BOOL, PCWSTR) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetFieldBitmap(ICredentialProviderCredential*, DWORD, HBITMAP) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetFieldComboBoxSelectedItem(ICredentialProviderCredential*, DWORD, DWORD) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE DeleteFieldComboBoxItem(ICredentialProviderCredential*, DWORD, DWORD) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE AppendFieldComboBoxItem(ICredentialProviderCredential*, DWORD, LPCWSTR) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetFieldSubmitButton(ICredentialProviderCredential*, DWORD, DWORD) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE OnCreatingWindow(HWND* w) override {*w=nullptr; return E_NOTIMPL;}
};

template<class F> bool pump(F until, DWORD patience=5'000) {
    const ULONGLONG end=GetTickCount64()+patience;
    for(;;) {
        MSG m;
        while(PeekMessageW(&m,nullptr,0,0,PM_REMOVE)) DispatchMessageW(&m);
        if(until()) return true;
        if(GetTickCount64()>=end) return false;
        MsgWaitForMultipleObjects(0,nullptr,FALSE,10,QS_ALLINPUT);
    }
}

// One tile DLL, loaded by its full path. Nothing is registered with Windows.
struct Library final {
    HMODULE module=nullptr;
    decltype(&DllGetClassObject) get=nullptr;
    decltype(&DllCanUnloadNow) can=nullptr;
    decltype(&T1TestSetup) setup=nullptr;
    explicit Library(PCWSTR name) {
        wchar_t path[MAX_PATH]={};
        DWORD n=GetModuleFileNameW(nullptr,path,MAX_PATH);
        while(n && path[n-1]!=L'\\') --n;
        lstrcpynW(path+n,name,int(MAX_PATH-n));
        module=LoadLibraryExW(path,nullptr,LOAD_LIBRARY_SEARCH_SYSTEM32);
        if(!module) return;
        get=reinterpret_cast<decltype(get)>(reinterpret_cast<void*>(GetProcAddress(module,"DllGetClassObject")));
        can=reinterpret_cast<decltype(can)>(reinterpret_cast<void*>(GetProcAddress(module,"DllCanUnloadNow")));
        setup=reinterpret_cast<decltype(setup)>(reinterpret_cast<void*>(GetProcAddress(module,"T1TestSetup")));
    }
};

// One sign-in screen, from its appearance to its end.
struct Screen final {
    static constexpr DWORD Nobody=99;
    UserList users;
    ProviderEvents changes;
    FieldEvents fields[Accounts::Most];
    Ptr<ICredentialProvider> provider;
    Ptr<ICredentialProviderSetUserArray> list;
    Ptr<ICredentialProviderCredential> tile[Accounts::Most];
    DWORD selected=Nobody;
    Screen()=default;
    Screen(const Screen&)=delete;
    Screen& operator=(const Screen&)=delete;
    ~Screen() {close();}

    void show(std::initializer_list<PCWSTR> sids) {
        users.count=0;
        for(PCWSTR sid : sids) users.users[users.count++].sid=sid;
    }
    bool open(const Library& dll, CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario=CPUS_LOGON) {
        Ptr<IClassFactory> factory;
        return dll.get(ClassId,IID_IClassFactory,factory.out())==S_OK
            && factory->CreateInstance(nullptr,IID_ICredentialProvider,provider.out())==S_OK
            && provider->SetUsageScenario(scenario,0)==S_OK
            && provider->QueryInterface(IID_ICredentialProviderSetUserArray,list.out())==S_OK
            && list->SetUserArray(&users)==S_OK && provider->Advise(&changes,77)==S_OK;
    }
    // That many tiles, and the one that signs in by itself.
    bool tiles(DWORD expected, DWORD chosen=Nobody) {
        DWORD count=99, first=99;
        BOOL now=2;
        return provider->GetCredentialCount(&count,&first,&now)==S_OK && count==expected
            && now==(chosen==Nobody ? FALSE : TRUE) && first==(chosen==Nobody ? CREDENTIAL_PROVIDER_NO_DEFAULT : chosen);
    }
    bool build() {
        DWORD count=99, first=99;
        BOOL now=2;
        if(provider->GetCredentialCount(&count,&first,&now)!=S_OK || !count || count>Accounts::Most) return false;
        for(DWORD i=0;i<count;++i)
            if(provider->GetCredentialAt(i,tile[i].put())!=S_OK || !fields[i].read(tile[i].get())
               || tile[i]->Advise(&fields[i])!=S_OK) return false;
        return true;
    }
    bool select(DWORD i=0, bool automatic=false) {
        if(!tile[i] && (!build() || !tile[i])) return false;
        if(selected!=Nobody && selected!=i) tile[selected]->SetDeselected();
        selected=i;
        BOOL now=2;
        return tile[i]->SetSelected(&now)==S_OK && now==(automatic ? TRUE : FALSE);
    }
    void leave() {
        if(selected!=Nobody) tile[selected]->SetDeselected();
        selected=Nobody;
        for(auto& one : tile) if(one) {one->UnAdvise(); one.reset();}
    }
    void close() {
        leave();
        if(provider) provider->UnAdvise();
        list.reset();
        provider.reset();
    }
    bool says(PCWSTR heading, DWORD i=0) const {return wcscmp(fields[i].heading,heading)==0;}
    bool waits_for(PCWSTR heading, DWORD i=0) {return pump([&]{return says(heading,i);});}
    // Nothing may still point at objects of a closed sign-in screen.
    bool released() const {
        for(const User& u : users.users) if(u.references()!=1) return false;
        for(const FieldEvents& f : fields) if(f.references()!=1 || f.foreign) return false;
        return users.references()==1 && changes.references()==1 && !changes.foreign;
    }
    // The tile offers nothing to sign in with.
    bool empty(DWORD i=0) {
        CREDENTIAL_PROVIDER_GET_SERIALIZATION_RESPONSE response=CPGSR_RETURN_CREDENTIAL_FINISHED;
        CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION data;
        FillMemory(&data,sizeof(data),0x5c);
        LPWSTR text=nullptr;
        CREDENTIAL_PROVIDER_STATUS_ICON icon=CPSI_ERROR;
        return SUCCEEDED(tile[i]->GetSerialization(&response,&data,&text,&icon))
            && response==CPGSR_NO_CREDENTIAL_NOT_FINISHED && !data.cbSerialization && !data.rgbSerialization && !text;
    }
    bool submit(CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* data, DWORD i=0) {
        CREDENTIAL_PROVIDER_GET_SERIALIZATION_RESPONSE response=CPGSR_NO_CREDENTIAL_NOT_FINISHED;
        LPWSTR text=nullptr;
        CREDENTIAL_PROVIDER_STATUS_ICON icon=CPSI_ERROR;
        return tile[i]->GetSerialization(&response,data,&text,&icon)==S_OK && response==CPGSR_RETURN_CREDENTIAL_FINISHED;
    }
    // After "credentials changed" Windows rebuilds the list and signs in with
    // the tile the provider names. All others have nothing to give.
    bool finish(CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* data, DWORD i=0) {
        leave();
        if(!build()) return false;
        DWORD count=0;
        for(DWORD k=0;k<Accounts::Most;++k) if(tile[k]) {++count; if(k!=i && !empty(k)) return false;}
        return tiles(count,i) && select(i,true) && submit(data,i);
    }
};
// Read the sign-in block the way Windows does, including its own protection.
inline bool holds(const CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION& data, KERB_LOGON_SUBMIT_TYPE type,
                  PCWSTR domain, PCWSTR user, PCWSTR password) {
    if(data.clsidCredentialProvider!=ClassId || data.cbSerialization<sizeof(KERB_INTERACTIVE_UNLOCK_LOGON)) return false;
    auto* logon=reinterpret_cast<const KERB_INTERACTIVE_UNLOCK_LOGON*>(data.rgbSerialization);
    if(logon->Logon.MessageType!=type || logon->LogonId.LowPart || logon->LogonId.HighPart) return false;
    ULONG_PTR next=sizeof(*logon);
    wchar_t text[3][512]={};
    const UNICODE_STRING* parts[]={&logon->Logon.LogonDomainName,&logon->Logon.UserName,&logon->Logon.Password};
    for(int i=0;i<3;++i) {
        auto offset=reinterpret_cast<ULONG_PTR>(parts[i]->Buffer);
        if(offset!=next || parts[i]->Length>1000 || offset+parts[i]->Length>data.cbSerialization) return false;
        CopyMemory(text[i],data.rgbSerialization+offset,parts[i]->Length);
        next=offset+parts[i]->Length;
    }
    if(next!=data.cbSerialization || wcscmp(text[0],domain)!=0 || wcscmp(text[1],user)!=0) return false;
    CRED_PROTECTION_TYPE kind=CredUnprotected;
    wchar_t plain[512]={};
    DWORD size=512;
    return CredIsProtectedW(text[2],&kind) && kind!=CredUnprotected && wcscmp(text[2],password)!=0
        && CredUnprotectW(FALSE,text[2],DWORD(wcslen(text[2])+1),plain,&size) && wcscmp(plain,password)==0;
}
} // namespace host
