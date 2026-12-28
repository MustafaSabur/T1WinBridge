/* Windows transport glue for the pinned T1Bridge sep_session and sep_operation.
 * The file handle and operation context are borrowed for one blocking call.
 * No relay buffers, credentials or command lines cross a process boundary.
 */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <bcrypt.h>
#include <string.h>
#include "sep_keybag.h"

typedef int (*win_xfer)(void *, const uint8_t *, uint8_t *, unsigned int);
struct win_session {
    void *user;
    win_xfer transfer;
    HANDLE lock;
    bool held;
    bool live;
};
static int ticks(void *c, uint64_t *v) {
    (void)c;
    if (!v) return -1;
    *v = GetTickCount64();
    return 0;
}
static int entropy(void *c, void *b, size_t n) {
    (void)c;
    if (!b || !n || n > ULONG_MAX) return -1;
    return BCryptGenRandom(NULL, b, (ULONG)n, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0 ? 0 : -1;
}
static int open_lock(void *c, int *fd) {
    struct win_session *s = c;
    if (!s || s->lock || !fd) return -1;
    s->lock = CreateMutexW(NULL,FALSE,L"Global\\T1Windows-Private-SEP-05AC-8600");
    if (!s->lock) return -1;
    *fd = 1;
    return 0;
}
static int try_lock(void *c, int fd, enum sep_operation_lock_mode mode) {
    struct win_session *s = c;
    /* Use the stronger exclusive lock even for a notification session. */
    if (!s || fd != 1 || !s->lock || s->held ||
        (mode != SEP_OPERATION_LOCK_EXCLUSIVE && mode != SEP_OPERATION_LOCK_SHARED))
        return -1;
    DWORD status = WaitForSingleObject(s->lock,0);
    if (status == WAIT_TIMEOUT) return 1;
    if (status == WAIT_ABANDONED) { ReleaseMutex(s->lock); return -1; }
    if (status != WAIT_OBJECT_0) return -1;
    s->held = true;
    return 0;
}
static int wait_ms(void *c, unsigned int delay) {
    (void)c;
    if (delay > SEP_OPERATION_LOCK_RETRY_MS) return -1;
    Sleep(delay);
    return 0;
}
static enum sep_operation_result acquire(void *c, unsigned int timeout, int *fd) {
    struct win_session *s = c;
    /* The sole WinUSB handle is already verified and open without sharing. */
    if (!s || !s->held || !s->user || !s->transfer || !timeout || s->live || !fd)
        return SEP_OPERATION_ERROR_USB;
    s->live = true;
    *fd = 2;
    return SEP_OPERATION_OK;
}
static int release(void *c,int fd) {
    struct win_session *s = c;
    if (fd == 2 && s->live) { s->live=false; return 0; }
    if (fd != 1 || !s->lock || s->live) return -1;
    int ok=!s->held || ReleaseMutex(s->lock);
    if (!CloseHandle(s->lock)) ok=0;
    s->lock=NULL;
    s->held=false;
    return ok ? 0 : -1;
}
static enum sep_urb_status transfer(struct win_session *s, const uint8_t *out, uint8_t *in, unsigned int timeout) {
    if (!s || !s->live || !s->held || (!out && !in) || timeout==0 || timeout>SEP_URB_MAX_TIMEOUT_MS)
        return SEP_URB_INVALID_STATE;
    switch(s->transfer(s->user,out,in,timeout)) {
        case 0: return SEP_URB_OK;
        case 1: return SEP_URB_TIMED_OUT;
        case 2: return SEP_URB_SHORT_TRANSFER;
        case 3: return SEP_URB_INTERRUPTED;
        default: return SEP_URB_TRANSFER_FAILED;
    }
}
static enum sep_urb_status exchange(void *c,const uint8_t *out,size_t sent,uint8_t *in,size_t capacity,unsigned int timeout) {
    if (!out || !in || sent!=SEP_URB_TRANSFER_SIZE || capacity!=SEP_URB_TRANSFER_SIZE) return SEP_URB_INVALID_ARGUMENT;
    return transfer(c,out,in,timeout);
}
static enum sep_urb_status send_only(void *c,const uint8_t *out,size_t sent,unsigned int timeout) {
    if (!out || sent!=SEP_URB_TRANSFER_SIZE) return SEP_URB_INVALID_ARGUMENT;
    return transfer(c,out,NULL,timeout);
}
static enum sep_urb_status receive_only(void *c,uint8_t *in,size_t capacity,unsigned int timeout) {
    if (!in || capacity!=SEP_URB_TRANSFER_SIZE) return SEP_URB_INVALID_ARGUMENT;
    return transfer(c,NULL,in,timeout);
}
static enum sep_urb_status drained(void *c) {
    struct win_session *s = c;
    /* The Rust callback drains/cancels every pending request before returning. */
    return s && s->live && s->held ? SEP_URB_OK : SEP_URB_CLEANUP_FAILED;
}
static int initialize(void *c,struct sep_session *session,struct sep_urb_transport *posix_transport,
                      int fd,uint64_t token,uint32_t index) {
    (void)posix_transport;
    if (fd!=2) return -1;
    const struct sep_session_transport_ops ops = {
        .context=c, .exchange=exchange, .send_only=send_only, .receive_only=receive_only,
        .destroy=drained, .monotonic_ms=ticks
    };
    return sep_session_init_with_ops(session,&ops,token,index);
}
static struct sep_operation_ops operations(struct win_session *s) {
    return (struct sep_operation_ops) {
        .context=s,.monotonic_ms=ticks,.entropy=entropy,.open_lock=open_lock,
        .try_lock=try_lock,.wait_ms=wait_ms,.open_sep=acquire,.close_fd=release,
        .initialize_session=initialize
    };
}
static enum sep_operation_result handshake_only(void *context,struct sep_operation *operation) {
    (void)context;
    return operation ? SEP_OPERATION_OK : SEP_OPERATION_ERROR_ARGUMENT;
}
/* Do the version and endpoint status handshake only. No keybag, credential,
 * calibration write, enrollment, or authentication API is called here. */
int t1_windows_negotiate(void *user,win_xfer io) {
    if (!user || !io) return SEP_OPERATION_ERROR_ARGUMENT;
    struct win_session state={.user=user,.transfer=io};
    const struct sep_operation_ops ops=operations(&state);
    int status=sep_operation_run_with_ops(&ops,4500,NULL,NULL,handshake_only,NULL);
    return state.held || state.live || state.lock ? SEP_OPERATION_ERROR_TEARDOWN : status;
}

/* Isolate the synthetic timeout test from all live device locks. No device,
 * external callback or caller-supplied transfer is accepted here. */
static int fake_lock(void *c, int *fd) {
    struct win_session *s = c;
    if (!s || s->lock || !fd) return -1;
    s->lock=CreateMutexW(NULL,FALSE,NULL);
    if (!s->lock) return -1;
    *fd=1;
    return 0;
}
static int fake_timeout(void *c,const uint8_t *out,uint8_t *in,unsigned int ms) {
    if (!c || !out || !in || !ms || ms>4500) return -1;
    ++*(int *)c;
    return 1;
}
int t1_windows_test_timeout(void) {
    int calls=0;
    struct win_session s={.user=&calls,.transfer=fake_timeout};
    struct sep_operation_ops ops=operations(&s);
    ops.open_lock=fake_lock;
    int rc=sep_operation_run_with_ops(&ops,4500,NULL,NULL,handshake_only,NULL);
    return s.held || s.live || s.lock || calls!=1 ? SEP_OPERATION_ERROR_TEARDOWN : rc;
}

/* Preserve the upstream bootstrap, notification handoff, authorization,
 * and teardown sequence. No caller-supplied key or credential is accepted.
 * The OS-specific store callbacks protect the new application's own state.
 */
_Static_assert(SEP_KEYSTORE_SECRET_SIZE==32 && SEP_KEYBAG_MAX_SERIALIZED_SIZE==32768,
               "review keybag material ABI");
_Static_assert(sizeof(struct sep_keybag_material)==32808, "unexpected material layout");
enum windows_task { BOOTSTRAP=1, NOTIFICATIONS, ENROLL, MATCH };
struct windows_lease {
    void *state;
    int (*load)(void *, struct sep_keybag_material *);
    int (*save)(void *, const struct sep_keybag_material *);
    sep_operation_cancelled cancel;
    sep_keybag_credential_callback authorized;
};
/* The T1 may still have something to say after its keys were loaded. Listen
 * until it was silent for one whole poll, but not longer than the limit. */
#define RELAY_POLL_MS 100
#define RELAY_LIMIT_MS 350
#define CLOCK_STEP_MS 16
struct notification {
    const struct windows_lease *owner;
    uint64_t ready_at;
    uint64_t looked_at;
};
/* `looked_at` is when the last poll began, or 0 before the first one. */
static int silent(uint64_t ready_at, uint64_t looked_at, uint64_t now) {
    if (!ready_at) return 0;
    if (now-ready_at >= RELAY_LIMIT_MS) return 1;
    return looked_at && now-looked_at >= RELAY_POLL_MS-CLOCK_STEP_MS;
}
int t1_windows_test_silence(void) {
    return !silent(0,0,5000) && !silent(1000,0,1000) && !silent(1000,1000,1040) &&
           !silent(1000,1040,1120) && silent(1000,1040,1140) && silent(1000,1000,1094) &&
           silent(1000,1340,1350) && !silent(1000,1330,1349);
}
static int ready(void *c) {
    struct notification *session=c;
    session->ready_at=GetTickCount64();
    session->looked_at=0;
    return 0;
}
static int finished(void *c) {
    struct notification *session=c;
    if (session->owner->cancel(session->owner->state)) return 1;
    /* The relay asks this right before each poll. */
    const uint64_t now=GetTickCount64(), before=session->looked_at;
    session->looked_at=session->ready_at ? now : 0;
    return silent(session->ready_at,before,now);
}
static _Thread_local int teardown_failed;
extern _Thread_local const char *t1_keybag_stage;
static int stage_code(int status) {
    static const char *const stages[] = {
        "load persisted state", "prepare caller resources", "initialize protocol state",
        "set keystore environment", "prepare device keybag", "create or load biometric keybag",
        "activate biometric keybag", "persist biometric keybag", "authorize enrollment credential",
        "authorize authentication credential", "publish authorized biometric keybag state",
        "lend authorized biometric credential", "prepare shared keybags", "load biometric keybag",
        "initialize ACM", "publish biometric keybag state", "begin notification lease",
        "publish relay readiness", "receive keybag notifications"
    };
    if (t1_keybag_stage && (status == SEP_OPERATION_ERROR_KEYBAG ||
        status == SEP_OPERATION_ERROR_ACM || status == SEP_OPERATION_ERROR_PERSISTENCE ||
        status == SEP_OPERATION_ERROR_SESSION || status == SEP_OPERATION_ERROR_TIMEOUT)) {
        for (size_t i = 0; i < sizeof(stages) / sizeof(*stages); ++i)
            if (strcmp(t1_keybag_stage,stages[i]) == 0) return -120 - (int)i;
    }
    return status;
}
static void on_close(int result) {
    if (result!=SEP_OPERATION_OK) teardown_failed=1;
}
int t1_windows_session(void *user,win_xfer io,enum windows_task task,const struct windows_lease *owner) {
    if (!user || !io || !owner || !owner->state || !owner->load ||
        !owner->save || !owner->authorized || !owner->cancel ||
        task<BOOTSTRAP || task>MATCH) return SEP_OPERATION_ERROR_ARGUMENT;
    struct win_session session={.user=user,.transfer=io};
    const struct sep_operation_ops ops=operations(&session);
    const struct sep_keybag_store_ops store={
        .context=owner->state,.load=owner->load,.persist_absent=owner->save
    };
    teardown_failed=0;
    t1_keybag_stage=NULL;
    sep_operation_cleanup_observer previous=sep_operation_set_cleanup_observer(on_close);
    int status;
    if (task==NOTIFICATIONS) {
        struct notification n={.owner=owner};
        status=sep_keybag_run_notification_relay_with_ops(
            &ops,&store,30000,RELAY_POLL_MS,finished,&n,ready,&n);
        if (status==0 && (!n.ready_at || owner->cancel(owner->state)))
            status=SEP_OPERATION_ERROR_CANCELLED;
    } else {
        status=sep_keybag_run_with_ops(&ops,&store,
            task==BOOTSTRAP ? SEP_KEYBAG_CREATE_IF_ABSENT : SEP_KEYBAG_EXISTING_ONLY,
            task==ENROLL ? SEP_KEYBAG_ENROLLMENT : SEP_KEYBAG_AUTHENTICATION,
            30000,owner->cancel,owner->state,owner->authorized,owner->state);
    }
    sep_operation_set_cleanup_observer(previous);
    return session.held || session.live || session.lock || teardown_failed
        ? SEP_OPERATION_ERROR_TEARDOWN : stage_code(status);
}
