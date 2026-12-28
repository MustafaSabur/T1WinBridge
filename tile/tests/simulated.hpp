// What the test program may set in the test build of the tile.
#pragma once
#include "../native/system.hpp"

struct Setup {
    bool allowed;
    int used, unused;
    t1::Accounts accounts;
    wchar_t pipe[200];
    t1::sys::Service service;
    t1::sys::Timing timing;
    DWORD input;
    int revealed;
};
#ifdef T1_SIMULATED
#define T1_TEST_ENTRY __declspec(dllexport)
#else
#define T1_TEST_ENTRY
#endif
extern "C" T1_TEST_ENTRY Setup* STDAPICALLTYPE T1TestSetup();
