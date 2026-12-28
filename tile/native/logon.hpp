// Turn the service's answer into the block Windows expects for a password
// sign-in, exactly as Windows' own password tile does.
#pragma once
#include "common.hpp"

namespace t1 {
// Whose sign-in this is. False if the answer is damaged.
bool owner(const Secret& bundle, Account* who) noexcept;
// Only for the account it belongs to. `out` belongs to Windows afterwards.
HRESULT pack(const Secret& bundle, const Account& who, CREDENTIAL_PROVIDER_USAGE_SCENARIO scenario,
             CREDENTIAL_PROVIDER_CREDENTIAL_SERIALIZATION* out) noexcept;
} // namespace t1
