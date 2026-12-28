// One request to the T1 service, on its own thread, so the sign-in screen
// never waits for the service.
#pragma once
#include "common.hpp"

namespace t1 {
enum class Phase : DWORD { Idle, Preparing, Touch, Missed, Granted, Ended };
// Same numbers as `Why` in service\src\signin.rs.
enum class Why : BYTE {
    None=0, NotReady=1, Unavailable=2, PasswordNeeded=3, PasswordChanged=4,
    NoTouch=5, NoMatch=6, NotSetUp=7, Stopped=8, NotHere=9
};
// Who may sign in: everyone who is asked for, or of them only the owner of the
// locked session. Same numbers as in service\src\signin.rs.
enum class Scope : BYTE { Everyone=1, Own=2 };
struct News {
    Phase phase=Phase::Idle;
    Why why=Why::None;
    BYTE missed=0;     // wrong fingers during this check
    BYTE tries=0;      // wrong fingers in a row, also from earlier checks
    BYTE most=0;       // that many, and Windows needs the password
    bool waits=false;  // starts again by itself when someone is back
    Account who;       // if it is about one person only
};

class Attempt final : public Counted<Attempt> {
    SRWLOCK lock_=SRWLOCK_INIT;
    HANDLE cancel_=nullptr;
    HWND window_;
    UINT message_;
    const Scope scope_;
    const Accounts accounts_;
    News news_;
    Secret grant_;
    void publish(Phase phase, Why why=Why::None, const Account& who={}) noexcept;
    void count(BYTE tries, BYTE most) noexcept;
    void run() noexcept;
    Why ask(Account* who) noexcept;
    static DWORD WINAPI enter(void* raw) noexcept;
public:
    // `window` gets `message` after every change.
    Attempt(HWND window, UINT message, Scope scope, const Accounts& accounts) noexcept
        : window_(window), message_(message), scope_(scope), accounts_(accounts) {}
    ~Attempt() {if(cancel_) CloseHandle(cancel_);}
    static Attempt* start(HWND window, UINT message, Scope scope, const Accounts& accounts) noexcept;
    // Returns at once. Nothing is published after this, and a password that
    // already arrived is wiped.
    void cancel() noexcept;
    News news() noexcept;
    bool take(Secret& out) noexcept;
};
// Tell the service that Windows refused this account's sign-in. Returns at once.
void report_refusal(const Account& who, DWORD status, DWORD detail) noexcept;
} // namespace t1
