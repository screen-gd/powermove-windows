/* Powermove notice: Windows panic guard for the libfx C ABI. */
#include <setjmp.h>

/* Keep setjmp and the guarded call in the same frame so longjmp can return
 * a panic to the caller using the Windows CRT's register and unwind support. */
int fx_windows_guarded_call(int (*call)(void *), void *context, void **saved) {
    jmp_buf buffer;
    *saved = &buffer;
    int status = setjmp(buffer);
    if (status != 0) {
        return status;
    }
    return call(context);
}

/* A panic jumps back to the guard without returning through the failed call. */
__declspec(noreturn) void fx_windows_unwind(void *saved, int status) {
    longjmp(*(jmp_buf *)saved, status);
}
