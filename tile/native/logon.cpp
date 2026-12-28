#include "logon.hpp"
#ifndef SECURITY_WIN32
#define SECURITY_WIN32
#endif
#include <ntsecapi.h>
#include <wincred.h>

namespace t1 {
namespace {
struct Part { const BYTE* data; DWORD bytes; };
enum { Sid, Domain, User, Password, PartCount };
// Exactly these length-prefixed UTF-16 texts, see `bundle` in service\src\signin.rs.
bool split(const Secret& bundle, Part (&parts)[PartCount]) noexcept {
    const BYTE* at=bundle.data();
    DWORD left=bundle.size();
    for(Part& part : parts) {
        if(left<2) return false;
        part.bytes=2u*(at[0]|(at[1]<<8));
        at+=2; left-=2;
        if(part.bytes>left) return false;
        part.data=at;
        at+=part.bytes; left-=part.bytes;
    }
    return left==0 && parts[User].bytes && parts[Password].bytes;
}
// Windows' own protection for a password on its way to the sign-in.
bool protect(const Part& password, Secret& out) noexcept {
    Secret plain;
    if(!plain.allocate(password.bytes+sizeof(wchar_t))) return false;
    CopyMemory(plain.data(),password.data,password.bytes);
    auto* text=reinterpret_cast<PWSTR>(plain.data());
    DWORD units=password.bytes/sizeof(wchar_t), size=0;
    if(wcslen(text)!=units) return false;
    if(CredProtectW(FALSE,text,units+1,nullptr,&size,nullptr) || GetLastError()!=ERROR_INSUFFICIENT_BUFFER
       || !size || size>4096 || !out.allocate((size+1)*sizeof(wchar_t))) return false;
    return CredProtectW(FALSE,text,units+1,reinterpret_cast<PWSTR>(out.data()),&size,nullptr);
}
// A Microsoft account comes with its mail address. Microsoft's own example signs it in the same
// way in both scenarios, as CredPackAuthenticationBuffer does.
bool online(const Part& domain) noexcept {
    constexpr wchar_t provider[]=L"MicrosoftAccount";
    return domain.bytes==sizeof(provider)-sizeof(wchar_t)
        && _wcsnicmp(reinterpret_cast<PCWSTR>(domain.data),provider,domain.bytes/sizeof(wchar_t))==0;
}
HRESULT negotiate(ULONG* package) noexcept {
    HANDLE lsa=nullptr;
    if(LsaConnectUntrusted(&lsa)<0) return E_FAIL;
    char name[]="Negotiate";
    LSA_STRING text={sizeof(name)-1,sizeof(name),name};
    NTSTATUS status=LsaLookupAuthenticationPackage(lsa,&text,package);
    LsaDeregisterLogonProcess(lsa);
    return status<0 ? E_FAIL : S_OK;
}
} // namespace

bool owner(const Secret& bundle, Account* who) noexcept {
    Part parts[PartCount];
    return split(bundle,parts)
        && who->set(reinterpret_cast<PCWSTR>(parts[Sid].data),parts[Sid].bytes/sizeof(wchar_t));
}
HRESULT pack(const Secret& bundle, const Account& who, CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario,
             CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* out) noexcept {
    if(!out) return E_POINTER;
    *out={};
    Part parts[PartCount];
    Account whose;
    Secret password;
    ULONG package=0;
    if(!owner(bundle,&whose) || !(whose==who) || !split(bundle,parts) || !protect(parts[Password],password)) return E_FAIL;
    if(FAILED(negotiate(&package))) return E_FAIL;
    parts[Password]={password.data(),DWORD(wcslen(reinterpret_cast<PCWSTR>(password.data()))*sizeof(wchar_t))};

    DWORD size=sizeof(KERB_INTERACTIVE_UNLOCK_LOGON);
    for(int i=Domain;i<PartCount;++i) {
        if(parts[i].bytes>0xfffe) return E_FAIL;
        size+=parts[i].bytes;
    }
    auto* raw=static_cast<BYTE*>(CoTaskMemAlloc(size));
    if(!raw) return E_OUTOFMEMORY;
    ZeroMemory(raw,size);
    auto* logon=reinterpret_cast<KERB_INTERACTIVE_UNLOCK_LOGON*>(raw);
    logon->Logon.MessageType=scenario==CPUS_UNLOCK_WORKSTATION && !online(parts[Domain])
        ? KerbWorkstationUnlockLogon : KerbInteractiveLogon;
    UNICODE_STRING* names[PartCount]={nullptr,&logon->Logon.LogonDomainName,&logon->Logon.UserName,&logon->Logon.Password};
    DWORD offset=sizeof(*logon);
    for(int i=Domain;i<PartCount;++i) {
        names[i]->Length=names[i]->MaximumLength=USHORT(parts[i].bytes);
        // Windows expects offsets from the start of the block, not addresses.
        names[i]->Buffer=reinterpret_cast<PWSTR>(ULONG_PTR(offset));
        CopyMemory(raw+offset,parts[i].data,parts[i].bytes);
        offset+=parts[i].bytes;
    }
    out->ulAuthenticationPackage=package;
    out->clsidCredentialProvider=ClassId;
    out->cbSerialization=size;
    out->rgbSerialization=raw;
    return S_OK;
}
} // namespace t1
