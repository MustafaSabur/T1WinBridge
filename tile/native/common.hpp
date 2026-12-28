// Shared basics for the sign-in tile. No exceptions, no global constructors:
// this code runs inside Windows' own sign-in program.
#pragma once
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#ifndef NOMINMAX
#define NOMINMAX
#endif
#include <windows.h>
#include <objbase.h>
#include <credentialprovider.h>
#include <shlguid.h>
#include <stdint.h>
#include <new>

namespace t1 {
// {4d131478-25fc-4bea-b890-808df8b207e7}
inline constexpr CLSID ClassId = {0x4d131478,0x25fc,0x4bea,{0xb8,0x90,0x80,0x8d,0xf8,0xb2,0x07,0xe7}};
enum Field : DWORD { Logo, Label, Heading, Detail, Action, FieldCount };

// Objects and threads that still need this DLL.
extern volatile LONG objects;

template<class T> struct Counted {
    volatile LONG refs=1;
    Counted() {InterlockedIncrement(&objects);}
    Counted(const Counted&)=delete;
    Counted& operator=(const Counted&)=delete;
    ~Counted() {InterlockedDecrement(&objects);}
    ULONG retain() noexcept {return static_cast<ULONG>(InterlockedIncrement(&refs));}
    ULONG release() noexcept {
        LONG n=InterlockedDecrement(&refs);
        if(n==0) {
            T* self=static_cast<T*>(this);
            self->~T();
            CoTaskMemFree(self);
        }
        return static_cast<ULONG>(n);
    }
};
template<class T, class... A> T* make(A&&... args) noexcept {
    void* m=CoTaskMemAlloc(sizeof(T));
    return m ? ::new(m) T(static_cast<A&&>(args)...) : nullptr;
}

template<typename T> class Ptr final {
    T* p_=nullptr;
public:
    Ptr()=default;
    Ptr(const Ptr&)=delete;
    Ptr& operator=(const Ptr&)=delete;
    ~Ptr() {reset();}
    T* get() const noexcept {return p_;}
    T* operator->() const noexcept {return p_;}
    explicit operator bool() const noexcept {return p_!=nullptr;}
    T** put() noexcept {reset(); return &p_;}
    void** out() noexcept {return reinterpret_cast<void**>(put());}
    void attach(T* v) noexcept {T* old=p_; p_=v; if(old) old->Release();}
    void reset(T* v=nullptr) noexcept {if(v) v->AddRef(); attach(v);}
};
struct Text final {
    LPWSTR p=nullptr;
    Text()=default;
    Text(const Text&)=delete;
    Text& operator=(const Text&)=delete;
    ~Text() {CoTaskMemFree(p);}
    LPWSTR* put() noexcept {CoTaskMemFree(p); p=nullptr; return &p;}
};
inline HRESULT copy_text(PCWSTR input, LPWSTR* output) noexcept {
    if(!output) return E_POINTER;
    *output=nullptr;
    if(!input) return E_INVALIDARG;
    size_t bytes=(wcslen(input)+1)*sizeof(wchar_t);
    *output=static_cast<PWSTR>(CoTaskMemAlloc(bytes));
    if(!*output) return E_OUTOFMEMORY;
    CopyMemory(*output,input,bytes);
    return S_OK;
}

// A Windows account, by its SID as text. Tiles, fingers and passwords are only
// ever joined by this.
struct Account final {
    static constexpr DWORD Most=184;
    wchar_t sid[Most+1]={};
    // Empty afterwards if the text is no SID.
    bool set(PCWSTR text, size_t units) noexcept {
        *sid=0;
        if(units<=4 || units>Most || wcsncmp(text,L"S-1-",4)!=0) return false;
        for(size_t i=0;i<units;++i) if(text[i]<=L' ' || text[i]>=0x7f) return false;
        CopyMemory(sid,text,units*sizeof(wchar_t));
        sid[units]=0;
        return true;
    }
    explicit operator bool() const noexcept {return *sid!=0;}
    bool operator==(const Account& other) const noexcept {return wcscmp(sid,other.sid)==0;}
};
struct Accounts final {
    static constexpr DWORD Most=5;
    Account list[Most];
    DWORD count=0;
    bool has(const Account& who) const noexcept {
        for(DWORD i=0;i<count;++i) if(list[i]==who) return true;
        return false;
    }
    // Nobody is in it twice.
    void add(const Account& who) noexcept {
        if(who && count<Most && !has(who)) list[count++]=who;
    }
    void remove(const Account& who) noexcept {
        for(DWORD i=0;i<count;++i) if(list[i]==who) {list[i]=list[--count]; return;}
    }
};

// Bytes that are wiped when they go out of use. Never copied, only moved.
class Secret final {
    BYTE* data_=nullptr;
    DWORD size_=0;
public:
    Secret()=default;
    Secret(const Secret&)=delete;
    Secret& operator=(const Secret&)=delete;
    ~Secret() {clear();}
    BYTE* data() const noexcept {return data_;}
    DWORD size() const noexcept {return size_;}
    explicit operator bool() const noexcept {return data_!=nullptr;}
    bool allocate(DWORD size) noexcept {
        clear();
        data_=static_cast<BYTE*>(HeapAlloc(GetProcessHeap(),HEAP_ZERO_MEMORY,size ? size : 1));
        size_=data_ ? size : 0;
        return data_!=nullptr;
    }
    void clear() noexcept {
        if(data_) {
            SecureZeroMemory(data_,size_);
            HeapFree(GetProcessHeap(),0,data_);
        }
        data_=nullptr; size_=0;
    }
    void take(Secret& other) noexcept {
        if(this==&other) return;
        clear();
        data_=other.data_; size_=other.size_;
        other.data_=nullptr; other.size_=0;
    }
};

HRESULT class_object(REFCLSID clsid, REFIID iid, void** out) noexcept;
HRESULT can_unload() noexcept;
} // namespace t1
