/* Playback fixture for the installed application's native capture protocol. */
#include <fcntl.h>
#include <io.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <windows.h>

int main(void) {
    const wchar_t *pcm_path = _wgetenv(L"CAPTIONFLOW_TEST_PCM");
    const wchar_t *done_path = _wgetenv(L"CAPTIONFLOW_TEST_PCM_DONE");
    FILE *pcm = pcm_path ? _wfopen(pcm_path, L"rb") : NULL;
    if (!pcm || !done_path || _setmode(_fileno(stdout), _O_BINARY) < 0) {
        return 1;
    }
    unsigned char frame[6400];
    size_t count;
    while ((count = fread(frame, 1, sizeof(frame), pcm)) > 0) {
        memset(frame + count, 0, sizeof(frame) - count);
        if (fwrite(frame, 1, sizeof(frame), stdout) != sizeof(frame) || fflush(stdout)) {
            return 1;
        }
        Sleep(100);
    }
    fclose(pcm);
    memset(frame, 0, sizeof(frame));
    for (unsigned i = 0;; i++) {
        if (fwrite(frame, 1, sizeof(frame), stdout) != sizeof(frame) || fflush(stdout)) {
            return 0;
        }
        if (i == 14) {
            FILE *done = _wfopen(done_path, L"wb");
            if (!done) {
                return 1;
            }
            fclose(done);
        }
        Sleep(100);
    }
}
