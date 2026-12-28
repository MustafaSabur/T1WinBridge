// Everything the tile needs from this PC. Tests replace system.cpp with
// tests\simulated.cpp, so they never use the real service or its settings.
#pragma once
#include "common.hpp"

namespace t1::sys {
// Whether the tile may exist at all in this process. Counts how often it was
// loaded without a sign-in since, and says no after three times. Only the
// service clears the count, after someone signed in.
bool allowed() noexcept;
// Whether this screen is for signing in. Changing a password is not, and never
// ends in a sign-in, so then this load is not counted.
void purpose(bool signs_in) noexcept;
// The accounts with a finger and a stored password. None if that cannot be read.
void accounts(Accounts* out) noexcept;
struct Service { bool installed; DWORD pid; };
Service service() noexcept;
PCWSTR pipe() noexcept;
// Changes whenever someone uses the keyboard, the trackpad or a mouse. Says
// nothing about which key.
DWORD last_input() noexcept;
// Windows' lock screen picture covers every tile until someone presses a key.
// This takes it away. Does nothing if it is gone already.
void reveal() noexcept;

struct Timing {
    DWORD patience;  // keep asking a service that is not ready yet
    DWORD retry;     // pause between two such requests
    DWORD silence;   // longest wait for the next message
    DWORD leave;     // after leaving the tile, before the check is stopped
    DWORD expire;    // an unused password is wiped after this
    DWORD settle;    // after a check, ignore the keyboard for this long: the
                     // Touch Bar comes back then, and that looks like a key
    DWORD watch;     // how often to look whether someone is back
    DWORD aside;     // to read that only the password helps, before the tile goes
    DWORD elsewhere; // like `expire`, if the finger belongs to somebody else than
                     // the selected name: time to choose the right one
};
const Timing& timing() noexcept;
} // namespace t1::sys
