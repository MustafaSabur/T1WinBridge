// Stands in for system.cpp in the test build. It reads no setting, writes
// nothing, and never asks for the real service.
#define T1_SIMULATED
#include "simulated.hpp"

static Setup setup={};
extern "C" T1_TEST_ENTRY Setup* STDAPICALLTYPE T1TestSetup() {return &setup;}

namespace t1::sys {
bool allowed() noexcept {return setup.allowed;}
void purpose(bool signs_in) noexcept {++(signs_in ? setup.used : setup.unused);}
void accounts(Accounts* out) noexcept {*out=setup.accounts;}
Service service() noexcept {return setup.service;}
PCWSTR pipe() noexcept {return setup.pipe;}
DWORD last_input() noexcept {return setup.input;}
void reveal() noexcept {++setup.revealed;}
const Timing& timing() noexcept {return setup.timing;}
} // namespace t1::sys
