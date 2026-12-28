// Touch ID tile for the Windows sign-in and lock screen.
//
// It adds one sign-in option to each account that has a finger and a stored
// password. It never hides or replaces the password and PIN options, has no
// filter, and makes no decision itself: it asks the T1 service, and passes on
// the sign-in the service hands out. The finger decides whose that is.
#include <initguid.h>
#include "attempt.hpp"
#include "logon.hpp"
#include "system.hpp"

extern "C" IMAGE_DOS_HEADER __ImageBase;

namespace t1 {
volatile LONG objects=0;
namespace {
volatile LONG locks=0;

struct FieldSpec { CREDENTIAL_PROVIDER_FIELD_TYPE type; PCWSTR label; const GUID* role; };
const FieldSpec fields[FieldCount]={
    {CPFT_TILE_IMAGE,L"Touch ID",&CPFG_CREDENTIAL_PROVIDER_LOGO},
    {CPFT_SMALL_TEXT,L"Touch ID",&CPFG_CREDENTIAL_PROVIDER_LABEL},
    {CPFT_LARGE_TEXT,L"Status",nullptr},
    {CPFT_SMALL_TEXT,L"What to do",nullptr},
    {CPFT_COMMAND_LINK,L"Use Touch ID",nullptr},
};
struct Words {
    PCWSTR title;
    wchar_t detail[256];
    bool action;
    Words(PCWSTR heading, PCWSTR text, bool link) noexcept : title(heading), detail{}, action(link) {
        lstrcpynW(detail,text,ARRAYSIZE(detail));
    }
    // The same, after "2 failed tries, 3 left."
    Words(PCWSTR heading, PCWSTR text, bool link, const News& news) noexcept : Words(heading,text,link) {
        if(!news.tries) return;
        const unsigned tries=news.tries, left=news.most-news.tries;
        PCWSTR noun=tries==1 ? L"try" : L"tries";
        if(left) wsprintfW(detail,L"%u failed %s, %u left. %.180s",tries,noun,left,text);
        else wsprintfW(detail,L"%u failed %s. %.180s",tries,noun,text);
    }
};
constexpr PCWSTR Retry=L"Choose Use Touch ID to try again, or use your password or PIN.";
constexpr PCWSTR Waits=L"Press a key or move the pointer to try again, or use your password or PIN.";
constexpr PCWSTR Save=L"Sign in with your password or PIN. Then save it again in Fingerprint Sign-in. An administrator can do that.";
constexpr PCWSTR SaveOther=L"Choose your own name and sign in with your password or PIN. Then save it again in Fingerprint Sign-in. An administrator can do that.";
// What the tile of `me` says.
Words describe(const News& news, const Account& me) noexcept {
    // The finger belongs to somebody else. Then the others can still go on.
    const bool other=news.who && !(news.who==me);
    switch(news.phase) {
    case Phase::Preparing:
        return {L"Getting Touch ID ready",L"Do not touch the sensor yet. This takes a few seconds.",false};
    case Phase::Touch:
        if(news.missed) return {L"Try again",L"Rest your enrolled finger lightly on the sensor.",false,news};
        return {L"Touch the sensor",L"Rest your finger on it lightly. Pressing it puts the Mac to sleep.",false,news};
    case Phase::Missed:
        return {L"Not recognized",L"Lift your finger.",false,news};
    case Phase::Granted:
        return {L"Finger recognized",other ? L"Signing in. If nothing happens, choose your own name." : L"Signing in.",false};
    case Phase::Ended:
        switch(news.why) {
        case Why::PasswordNeeded:
            // Also for a sign-in that was not finished, whatever the count.
            return {L"Use your password once",other ? L"Choose your own name and sign in with your password or PIN. After that, Touch ID works again."
                                                    : L"Sign in with your password or PIN. After that, Touch ID works again.",
                    other,news.tries<news.most ? News{} : news};
        case Why::PasswordChanged:
            return {L"The stored password is out of date",other ? SaveOther : Save,other};
        case Why::NotSetUp:
            return {L"Touch ID is not set up",other ? SaveOther : Save,other};
        case Why::NotHere:
            return {L"Not on this screen",L"This finger belongs to an account that cannot sign in here.",true};
        case Why::NoTouch:
            return {L"No finger was detected",news.waits ? Waits : Retry,true,news};
        case Why::NoMatch:
            return {L"Finger not recognized",Retry,true,news};
        case Why::Stopped:
            return {L"Touch ID stopped",news.waits ? Waits : Retry,true};
        default:
            return {L"Touch ID is not available",L"Use your password or PIN. If this keeps happening, hold Shift while choosing Shut down, then start the Mac.",true};
        }
    default:
        return {L"Touch ID",L"Choose Use Touch ID to start.",true};
    }
}

// The mark from tile.rc. Windows deletes the copy it gets.
HRESULT logo(HBITMAP* out) noexcept {
    if(!out) return E_POINTER;
    *out=static_cast<HBITMAP>(LoadImageW(reinterpret_cast<HINSTANCE>(&__ImageBase),MAKEINTRESOURCEW(1),
                                         IMAGE_BITMAP,0,0,LR_CREATEDIBSECTION));
    return *out ? S_OK : E_OUTOFMEMORY;
}
#define T1_REFS \
 ULONG STDMETHODCALLTYPE AddRef() override {return retain();} \
 ULONG STDMETHODCALLTYPE Release() override {return release();}

// One person's tile. Told about changes it should show.
struct View {
    const Account account;
    virtual void show(const News& news) noexcept = 0;
protected:
    explicit View(const Account& who) noexcept : account(who) {}
    ~View()=default;
};

// State shared by the provider and its tiles, with one check for all of them.
// Everything here runs on the sign-in screen's own thread. News from the service
// arrives as a message to a hidden window that belongs to that thread.
class Core final : public Counted<Core> {
    static constexpr UINT Changed=WM_APP+1;
    static constexpr UINT_PTR LeaveTimer=1, ExpireTimer=2, SettleTimer=3, WatchTimer=4,
                              AsideTimer=5, HintTimer=6;
    // Checks in a row that may start without anyone choosing the tile. Many
    // checks for nobody, say because of a pointer that never rests, could lock
    // up the T1.
    static constexpr unsigned MaxReturns=5;
    HWND window_=nullptr;
    Attempt* attempt_=nullptr;
    News news_;
    Secret grant_;
    Account owner_;       // of `grant_`, while there is one
    DWORD input_=0;
    unsigned returns_=0;
    View* selected_=nullptr;
    Accounts offered_;    // everyone with a tile here
    Accounts aside_;      // whose tile stepped aside, until the end of this sign-in screen
    Ptr<ICredentialProviderEvents> events_;
    UINT_PTR context_=0;

    static LRESULT CALLBACK proc(HWND window, UINT message, WPARAM w, LPARAM l) noexcept {
        auto* self=reinterpret_cast<Core*>(GetWindowLongPtrW(window,GWLP_USERDATA));
        if(!self || (message!=Changed && message!=WM_TIMER)) return DefWindowProcW(window,message,w,l);
        self->retain();
        if(message==Changed) self->changed();
        else {
            KillTimer(window,w);
            if(w==LeaveTimer) self->stop();
            if(w==ExpireTimer) self->expire();
            if(w==SettleTimer) self->settled();
            if(w==WatchTimer) self->look();
            if(w==AsideTimer) self->step_aside();
            if(w==HintTimer && self->grant_) sys::reveal();
        }
        self->release();
        return 0;
    }
    bool open() noexcept {
        if(window_) return true;
        window_=CreateWindowExW(0,L"STATIC",nullptr,0,0,0,0,0,HWND_MESSAGE,nullptr,nullptr,nullptr);
        if(!window_) return false;
        SetWindowLongPtrW(window_,GWLP_USERDATA,reinterpret_cast<LONG_PTR>(this));
        SetWindowLongPtrW(window_,GWLP_WNDPROC,reinterpret_cast<LONG_PTR>(&proc));
        return true;
    }
    void drop() noexcept {
        if(!attempt_) return;
        attempt_->cancel();
        attempt_->release();
        attempt_=nullptr;
    }
    void set(Phase phase, Why why=Why::None) noexcept {
        news_={};
        news_.phase=phase;
        news_.why=why;
    }
    void show() noexcept {if(selected_) selected_->show(news_);}
    // Nothing to sign in with any more, and why.
    void wipe(Why why) noexcept {
        grant_.clear();
        if(window_) KillTimer(window_,ExpireTimer);
        set(Phase::Ended,why);
        show();
    }
    void changed() noexcept {
        if(!attempt_) return;
        const BYTE before=news_.missed;
        news_=attempt_->news();
        const bool missed=news_.missed!=before;
        if(news_.phase==Phase::Granted) {
            const bool ready=attempt_->take(grant_) && owner(grant_,&owner_);
            drop();
            if(!ready) return wipe(Why::Unavailable);
            if(!offered_.has(owner_)) return wipe(Why::NotHere);
            news_.who=owner_;
            aside_.remove(owner_);
            show();
            if(!grant_) return;
            const bool other=!own();
            // Windows now asks again, finds a finished sign-in, and uses it.
            Ptr<ICredentialProviderEvents> events;
            events.reset(events_.get());
            if(!events || !SetTimer(window_,ExpireTimer,other ? sys::timing().elsewhere : sys::timing().expire,nullptr)
               || FAILED(events->CredentialsChanged(context_))) return expire();
            // Not proven: that Windows also does this for a name that is not the
            // selected one. If not, this person has to read what to do.
            if(other && grant_) SetTimer(window_,HintTimer,sys::timing().aside,nullptr);
            return;
        }
        if(news_.phase==Phase::Ended) {
            drop();
            // Nobody was there, or the Mac went to sleep. Start again when
            // someone is back, so they need not choose anything.
            // Not if they chose another tile meanwhile, and type their password there.
            if((news_.why==Why::NoTouch || news_.why==Why::Stopped) && returns_<MaxReturns && selected_)
                SetTimer(window_,SettleTimer,sys::timing().settle,nullptr);
            if(news_.why==Why::PasswordNeeded && selected_)
                SetTimer(window_,AsideTimer,sys::timing().aside,nullptr);
        }
        // Behind the lock screen picture nobody would see what went wrong.
        const bool touched=missed || news_.who;
        show();
        if(touched) sys::reveal();
    }
    // Only the password or PIN helps now. A tile cannot select another one, but
    // without this one Windows shows them by itself. Never do this to someone who
    // already chose another tile: a new list would clear what they typed.
    void step_aside() noexcept {
        if(!selected_ || attempt_ || grant_ || news_.phase!=Phase::Ended || news_.why!=Why::PasswordNeeded) return;
        const Accounts before=aside_;
        if(!news_.who) aside_=offered_;
        else if(offered_.has(news_.who)) aside_.add(news_.who);
        if(aside_.count==before.count) return;
        Ptr<ICredentialProviderEvents> events;
        events.reset(events_.get());
        if(!events || FAILED(events->CredentialsChanged(context_))) aside_=before;
    }
    void settled() noexcept {
        if(attempt_ || grant_ || news_.phase!=Phase::Ended) return;
        input_=sys::last_input();
        news_.waits=watch();
        show();
    }
    void unwait() noexcept {
        if(window_) {
            KillTimer(window_,SettleTimer);
            KillTimer(window_,WatchTimer);
        }
        news_.waits=false;
    }
    bool watch() noexcept {return SetTimer(window_,WatchTimer,sys::timing().watch,nullptr)!=0;}
    void look() noexcept {
        if(attempt_ || grant_ || !news_.waits) return;
        if(sys::last_input()==input_) {watch(); return;}
        ++returns_;
        begin();
    }
    void begin() noexcept {
        if(attempt_ || grant_) return;
        const Scope scope=scenario==CPUS_UNLOCK_WORKSTATION ? Scope::Own : Scope::Everyone;
        if(offered_.count && open()) attempt_=Attempt::start(window_,Changed,scope,offered_);
        if(attempt_) set(Phase::Preparing);
        else set(Phase::Ended,Why::Unavailable);
        show();
    }
    // The finished sign-in belongs to the selected tile.
    bool own() const noexcept {return selected_ && selected_->account==owner_;}
    void expire() noexcept {
        if(!grant_) return;
        if(own()) return wipe(Why::Unavailable);
        // Only the name was wrong. But the service gives this password only once.
        wipe(Why::PasswordNeeded);
        news_.who=owner_;
        show();
    }
public:
    CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario=CPUS_INVALID;
    ~Core() {close();}
    const News& news() const noexcept {return news_;}
    // A finished sign-in waits, and it is this person's.
    bool ready(const Account& who) const noexcept {return grant_ && owner_==who;}
    bool aside(const Account& who) const noexcept {return aside_.has(who);}
    void advise(ICredentialProviderEvents* events, UINT_PTR context) noexcept {
        events_.reset(events);
        context_=context;
    }
    // Everyone with a tile on this screen.
    void offer(const Accounts& now) noexcept {
        bool same=now.count==offered_.count;
        for(DWORD i=0;i<now.count;++i) same=same && offered_.has(now.list[i]);
        offered_=now;
        for(DWORD i=aside_.count;i--;) if(!now.has(aside_.list[i])) aside_.remove(aside_.list[i]);
        if(grant_ && !now.has(owner_)) wipe(Why::NotHere);
        if(!attempt_ || same) return;
        // The running check asked for others.
        drop();
        set(Phase::Idle);
        if(selected_) begin();
    }
    // The tile was selected, or its link was chosen. A check that already runs,
    // or a sign-in that waits, is kept: it is for all tiles.
    void start(View* tile) noexcept {
        selected_=tile;
        if(window_) {
            KillTimer(window_,LeaveTimer);
            KillTimer(window_,AsideTimer);
        }
        unwait();
        returns_=0;
        if(attempt_ || grant_) show();
        else begin();
    }
    // The tile was left. Windows also does this for a moment when it only
    // rebuilds the list, so wait a little before giving up.
    void leave(const View* tile) noexcept {
        if(selected_!=tile) return;
        selected_=nullptr;
        if(window_) KillTimer(window_,AsideTimer);
        unwait();
        if(attempt_ && !SetTimer(window_,LeaveTimer,sys::timing().leave,nullptr)) stop();
    }
    void stop() noexcept {
        if(!attempt_) return;
        drop();
        set(Phase::Idle);
        show();
    }
    HRESULT finish(const Account& who, CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* out) noexcept {
        Secret grant;
        grant.take(grant_);
        if(window_) KillTimer(window_,ExpireTimer);
        HRESULT hr=pack(grant,who,scenario,out);
        if(FAILED(hr)) wipe(Why::Unavailable);
        return hr;
    }
    void refused(const Account& who, NTSTATUS status, NTSTATUS detail) noexcept {
        // The service hears one caller at a time, and this must not get lost.
        drop();
        report_refusal(who,static_cast<DWORD>(status),static_cast<DWORD>(detail));
        // Somebody already goes on. That has its own words.
        if(grant_) return;
        set(Phase::Ended,Why::PasswordNeeded);
        news_.who=who;
        // It makes room for the others. Alone, it can stay and say what to do.
        if(selected_ && window_ && offered_.count>1) SetTimer(window_,AsideTimer,sys::timing().aside,nullptr);
        show();
    }
    // The end of this sign-in screen. The password is wiped if it was unused.
    void close() noexcept {
        selected_=nullptr;
        aside_={};
        events_.reset();
        drop();
        grant_.clear();
        set(Phase::Idle);
        if(window_) {
            SetWindowLongPtrW(window_,GWLP_USERDATA,0);
            if(!DestroyWindow(window_)) {
                // Another thread owns the window. Keep its procedure loaded.
                HMODULE self=nullptr;
                GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS|GET_MODULE_HANDLE_EX_FLAG_PIN,
                                   reinterpret_cast<PCWSTR>(&proc),&self);
            }
            window_=nullptr;
        }
    }
};
struct CoreRef final {
    Core* p;
    explicit CoreRef(Core* core) noexcept : p(core) {if(p) p->retain();}
    CoreRef(const CoreRef&)=delete;
    CoreRef& operator=(const CoreRef&)=delete;
    ~CoreRef() {if(p) p->release();}
    Core* operator->() const noexcept {return p;}
};

class Credential final : public ICredentialProviderCredential2, public View, public Counted<Credential> {
    CoreRef core_;
    Ptr<ICredentialProviderCredentialEvents> events_;
    static CREDENTIAL_PROVIDER_FIELD_STATE action(const Words& words) noexcept {
        return words.action ? CPFS_DISPLAY_IN_SELECTED_TILE : CPFS_HIDDEN;
    }
public:
    Credential(Core* core, const Account& who) noexcept : View(who), core_(core) {}
    ~Credential() {core_->leave(this);}
    T1_REFS
    void show(const News& news) noexcept override {
        // The sign-in screen may drop this tile from inside a callback.
        AddRef();
        const Words words=describe(news,account);
        Ptr<ICredentialProviderCredentialEvents> events;
        events.reset(events_.get());
        if(events) {
            events->SetFieldString(this,Heading,words.title);
            events->SetFieldString(this,Detail,words.detail);
            events->SetFieldState(this,Action,action(words));
        }
        Release();
    }
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(iid!=IID_IUnknown && iid!=IID_ICredentialProviderCredential && iid!=IID_ICredentialProviderCredential2)
            return E_NOINTERFACE;
        *out=static_cast<ICredentialProviderCredential2*>(this);
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetUserSid(LPWSTR* sid) override {return copy_text(account.sid,sid);}
    HRESULT STDMETHODCALLTYPE Advise(ICredentialProviderCredentialEvents* events) override {
        if(!events) return E_POINTER;
        events_.reset(events);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE UnAdvise() override {
        events_.reset();
        core_->leave(this);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetSelected(BOOL* automatic) override {
        if(!automatic) return E_POINTER;
        *automatic=core_->ready(account);
        core_->start(this);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetDeselected() override {core_->leave(this); return S_OK;}
    HRESULT STDMETHODCALLTYPE GetFieldState(DWORD id, CREDENTIAL_PROVIDER_FIELD_STATE* state,
                                            CREDENTIAL_PROVIDER_FIELD_INTERACTIVE_STATE* interaction) override {
        if(!state || !interaction) return E_POINTER;
        *state=CPFS_HIDDEN;
        *interaction=CPFIS_NONE;
        if(id>=FieldCount) return E_INVALIDARG;
        *state=id==Action ? action(describe(core_->news(),account))
              : id==Logo || id==Label ? CPFS_DISPLAY_IN_BOTH : CPFS_DISPLAY_IN_SELECTED_TILE;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetStringValue(DWORD id, LPWSTR* out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        const Words words=describe(core_->news(),account);
        if(id==Heading) return copy_text(words.title,out);
        if(id==Detail) return copy_text(words.detail,out);
        return id==Label || id==Action ? copy_text(fields[id].label,out) : E_INVALIDARG;
    }
    HRESULT STDMETHODCALLTYPE GetBitmapValue(DWORD id, HBITMAP* out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        return id==Logo ? logo(out) : E_INVALIDARG;
    }
    HRESULT STDMETHODCALLTYPE CommandLinkClicked(DWORD id) override {
        if(id!=Action) return E_INVALIDARG;
        core_->start(this);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetSerialization(CREDENTIAL_PROVIDER_GET_SERIALIZATION_RESPONSE* response,
                                               CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* data, LPWSTR* message,
                                               CREDENTIAL_PROVIDER_STATUS_ICON* icon) override {
        if(response) *response=CPGSR_NO_CREDENTIAL_NOT_FINISHED;
        if(data) *data={};
        if(message) *message=nullptr;
        if(icon) *icon=CPSI_NONE;
        if(!response || !data) return E_POINTER;
        if(!core_->ready(account)) return S_OK;
        HRESULT hr=core_->finish(account,data);
        if(SUCCEEDED(hr)) *response=CPGSR_RETURN_CREDENTIAL_FINISHED;
        return hr;
    }
    HRESULT STDMETHODCALLTYPE ReportResult(NTSTATUS status, NTSTATUS detail, LPWSTR* message,
                                           CREDENTIAL_PROVIDER_STATUS_ICON* icon) override {
        if(message) *message=nullptr;
        if(icon) *icon=CPSI_NONE;
        if(status>=0) return S_OK;
        core_->refused(account,status,detail);
        if(icon) *icon=CPSI_ERROR;
        return message ? copy_text(L"Windows did not accept the stored password. Sign in with your password or PIN.",message) : S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetCheckboxValue(DWORD, BOOL*, LPWSTR*) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE GetSubmitButtonValue(DWORD, DWORD*) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE GetComboBoxValueCount(DWORD, DWORD*, DWORD*) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE GetComboBoxValueAt(DWORD, DWORD, LPWSTR*) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetStringValue(DWORD, LPCWSTR) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetCheckboxValue(DWORD, BOOL) override {return E_NOTIMPL;}
    HRESULT STDMETHODCALLTYPE SetComboBoxSelectedValue(DWORD, DWORD) override {return E_NOTIMPL;}
};

class Provider final : public ICredentialProvider, public ICredentialProviderSetUserArray, public Counted<Provider> {
    CoreRef core_;
    Accounts listed_;                        // have a finger and a stored password
    Ptr<Credential> tiles_[Accounts::Most];  // for those of them who are on this screen
    // The tiles without those that stepped aside.
    Credential* shown(DWORD index) const noexcept {
        if(core_->scenario==CPUS_INVALID) return nullptr;
        for(const auto& tile : tiles_) {
            if(!tile || core_->aside(tile->account)) continue;
            if(!index) return tile.get();
            --index;
        }
        return nullptr;
    }
    Credential* tile_of(const Account& who) const noexcept {
        for(const auto& tile : tiles_) if(tile && tile->account==who) return tile.get();
        return nullptr;
    }
public:
    explicit Provider(Core* core) noexcept : core_(core) {}
    ~Provider() {core_->close();}
    T1_REFS
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(iid==IID_IUnknown || iid==IID_ICredentialProvider) *out=static_cast<ICredentialProvider*>(this);
        else if(iid==IID_ICredentialProviderSetUserArray) *out=static_cast<ICredentialProviderSetUserArray*>(this);
        else return E_NOINTERFACE;
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetUsageScenario(CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario, DWORD) override {
        core_->scenario=CPUS_INVALID;
        // Not for administrator prompts, password changes or network sign-in.
        const bool ours=scenario==CPUS_LOGON || scenario==CPUS_UNLOCK_WORKSTATION;
        sys::purpose(ours);
        if(!ours) return E_NOTIMPL;
        // Without a stored password there is no tile, but that is no error.
        sys::accounts(&listed_);
        core_->scenario=scenario;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetSerialization(const CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION*) override {
        return E_NOTIMPL;
    }
    HRESULT STDMETHODCALLTYPE Advise(ICredentialProviderEvents* events, UINT_PTR context) override {
        if(!events) return E_POINTER;
        core_->advise(events,context);
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE UnAdvise() override {
        core_->close();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE SetUserArray(ICredentialProviderUserArray* users) override {
        // In Windows' order. Whoever was there before keeps their tile.
        Ptr<Credential> tiles[Accounts::Most];
        Accounts offered;
        DWORD count=0;
        if(users && FAILED(users->GetCount(&count))) count=0;
        for(DWORD i=0;i<count && i<256 && offered.count<Accounts::Most;++i) {
            Ptr<ICredentialProviderUser> user;
            Text sid;
            Account who;
            if(FAILED(users->GetAt(i,user.put())) || !user || FAILED(user->GetSid(sid.put())) || !sid.p
               || !who.set(sid.p,wcslen(sid.p)) || !listed_.has(who) || offered.has(who)) continue;
            auto& tile=tiles[offered.count];
            if(Credential* old=tile_of(who)) tile.reset(old);
            else tile.attach(make<Credential>(core_.p,who));
            if(tile) offered.add(who);
        }
        for(DWORD i=0;i<Accounts::Most;++i) tiles_[i].reset(tiles[i].get());
        core_->offer(offered);
        return users ? S_OK : E_POINTER;
    }
    HRESULT STDMETHODCALLTYPE GetFieldDescriptorCount(DWORD* count) override {
        if(!count) return E_POINTER;
        *count=FieldCount;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetFieldDescriptorAt(DWORD index, CREDENTIAL_PROVIDER_FIELD_DESCRIPTOR** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(index>=FieldCount) return E_INVALIDARG;
        auto* field=static_cast<CREDENTIAL_PROVIDER_FIELD_DESCRIPTOR*>(CoTaskMemAlloc(sizeof(CREDENTIAL_PROVIDER_FIELD_DESCRIPTOR)));
        if(!field) return E_OUTOFMEMORY;
        *field={};
        field->dwFieldID=index;
        field->cpft=fields[index].type;
        if(fields[index].role) field->guidFieldType=*fields[index].role;
        HRESULT hr=copy_text(fields[index].label,&field->pszLabel);
        if(FAILED(hr)) {CoTaskMemFree(field); return hr;}
        *out=field;
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetCredentialCount(DWORD* count, DWORD* chosen, BOOL* automatic) override {
        if(!count || !chosen || !automatic) return E_POINTER;
        // Windows chooses the default itself, except for a finished sign-in.
        *count=0;
        *chosen=CREDENTIAL_PROVIDER_NO_DEFAULT;
        *automatic=FALSE;
        while(const Credential* tile=shown(*count)) {
            if(core_->ready(tile->account)) {*chosen=*count; *automatic=TRUE;}
            ++*count;
        }
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE GetCredentialAt(DWORD index, ICredentialProviderCredential** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        Credential* tile=shown(index);
        return tile ? tile->QueryInterface(IID_ICredentialProviderCredential,reinterpret_cast<void**>(out)) : E_INVALIDARG;
    }
};

class Factory final : public IClassFactory, public Counted<Factory> {
public:
    T1_REFS
    HRESULT STDMETHODCALLTYPE QueryInterface(REFIID iid, void** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(iid!=IID_IUnknown && iid!=IID_IClassFactory) return E_NOINTERFACE;
        *out=static_cast<IClassFactory*>(this);
        AddRef();
        return S_OK;
    }
    HRESULT STDMETHODCALLTYPE CreateInstance(IUnknown* outer, REFIID iid, void** out) override {
        if(!out) return E_POINTER;
        *out=nullptr;
        if(outer) return CLASS_E_NOAGGREGATION;
        Core* core=make<Core>();
        if(!core) return E_OUTOFMEMORY;
        Ptr<Provider> value;
        value.attach(make<Provider>(core));
        core->release();
        return value ? value->QueryInterface(iid,out) : E_OUTOFMEMORY;
    }
    HRESULT STDMETHODCALLTYPE LockServer(BOOL lock) override {
        if(lock) InterlockedIncrement(&locks);
        else InterlockedDecrement(&locks);
        return S_OK;
    }
};
#undef T1_REFS
} // namespace

HRESULT class_object(REFCLSID id, REFIID iid, void** out) noexcept {
    if(!out) return E_POINTER;
    *out=nullptr;
    if(id!=ClassId || !sys::allowed()) return CLASS_E_CLASSNOTAVAILABLE;
    Ptr<Factory> factory;
    factory.attach(make<Factory>());
    return factory ? factory->QueryInterface(iid,out) : E_OUTOFMEMORY;
}
HRESULT can_unload() noexcept {
    return InterlockedCompareExchange(&objects,0,0)==0 && InterlockedCompareExchange(&locks,0,0)==0 ? S_OK : S_FALSE;
}
} // namespace t1

STDAPI DllGetClassObject(REFCLSID id, REFIID iid, void** out) {return t1::class_object(id,iid,out);}
STDAPI DllCanUnloadNow() {return t1::can_unload();}
