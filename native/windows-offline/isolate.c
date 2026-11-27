#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <accctrl.h>
#include <aclapi.h>
#include <userenv.h>
#include <stdio.h>
#include <stdlib.h>
#include <wchar.h>

static const wchar_t profile[] = L"HGskrd.CaptionFlowOffline.Inference";

static int fail(const wchar_t *operation, DWORD error) {
    fwprintf(stderr, L"CaptionFlow isolation: %ls failed (0x%08lx).\n", operation, (unsigned long)error);
    return 1;
}

static DWORD allow_installed_files(wchar_t *folder, PSID sid) {
    PACL previous = NULL, updated = NULL;
    PSECURITY_DESCRIPTOR descriptor = NULL;
    DWORD error = GetNamedSecurityInfoW(folder, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                                        NULL, NULL, &previous, NULL, &descriptor);
    if (error == ERROR_SUCCESS) {
        EXPLICIT_ACCESSW access = {0};
        access.grfAccessPermissions = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE;
        access.grfAccessMode = SET_ACCESS;
        access.grfInheritance = SUB_CONTAINERS_AND_OBJECTS_INHERIT;
        access.Trustee.TrusteeForm = TRUSTEE_IS_SID;
        access.Trustee.TrusteeType = TRUSTEE_IS_USER;
        access.Trustee.ptstrName = (LPWSTR)sid;
        error = SetEntriesInAclW(1, &access, previous, &updated);
        if (error == ERROR_SUCCESS)
            error = SetNamedSecurityInfoW(folder, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION,
                                          NULL, NULL, updated, NULL);
    }
    LocalFree(updated);
    LocalFree(descriptor);
    return error;
}

static wchar_t *child_command(void) {
    wchar_t *command = GetCommandLineW();
    if (*command == L'"') {
        ++command;
        while (*command && *command != L'"') ++command;
        if (*command) ++command;
    } else {
        while (*command && *command != L' ' && *command != L'\t') ++command;
    }
    while (*command == L' ' || *command == L'\t') ++command;
    return command;
}

static int launch(const wchar_t *program, PSID sid) {
    SECURITY_CAPABILITIES capabilities = {0};
    capabilities.AppContainerSid = sid;
    STARTUPINFOEXW startup = {0};
    startup.StartupInfo.cb = sizeof(startup);
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    DWORD std_ids[] = {STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE};
    HANDLE handles[3] = {0};
    HANDLE parent = GetCurrentProcess();
    PROCESS_INFORMATION child = {0};
    HANDLE job = NULL;
    wchar_t *command = NULL, *directory = NULL;
    BOOL attributes_ready = FALSE;
    SIZE_T size = 0;
    DWORD exit_code = 1;
    const wchar_t *step = L"prepare standard handles";

    for (unsigned i = 0; i < 3; ++i) {
        HANDLE source = GetStdHandle(std_ids[i]);
        if (!source || source == INVALID_HANDLE_VALUE ||
            !DuplicateHandle(parent, source, parent, &handles[i], 0, TRUE, DUPLICATE_SAME_ACCESS))
            goto error;
    }
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];

    step = L"configure AppContainer and handle list";
    InitializeProcThreadAttributeList(NULL, 2, 0, &size);
    startup.lpAttributeList = HeapAlloc(GetProcessHeap(), 0, size);
    if (!startup.lpAttributeList || !InitializeProcThreadAttributeList(startup.lpAttributeList, 2, 0, &size))
        goto error;
    attributes_ready = TRUE;
    if (!UpdateProcThreadAttribute(startup.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                                   &capabilities, sizeof(capabilities), NULL, NULL) ||
        !UpdateProcThreadAttribute(startup.lpAttributeList, 0, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                                   handles, sizeof(handles), NULL, NULL))
        goto error;

    step = L"create worker lifetime job";
    job = CreateJobObjectW(NULL, NULL);
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION limits = {0};
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!job || !SetInformationJobObject(job, JobObjectExtendedLimitInformation, &limits, sizeof(limits)))
        goto error;

    step = L"create isolated worker";
    command = _wcsdup(child_command());
    directory = _wcsdup(program);
    if (!command || !directory) {
        SetLastError(ERROR_OUTOFMEMORY);
        goto error;
    }
    wchar_t *separator = wcsrchr(directory, L'\\');
    if (!separator) {
        SetLastError(ERROR_BAD_PATHNAME);
        goto error;
    }
    *separator = 0;
    if (!CreateProcessW(program, command, NULL, NULL, TRUE,
                                      EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                        NULL, directory, &startup.StartupInfo, &child))
        goto error;

    step = L"attach isolated worker to job";
    if (!AssignProcessToJobObject(job, child.hProcess)) goto error;
    step = L"start isolated worker";
    if (ResumeThread(child.hThread) == (DWORD)-1) goto error;
    for (unsigned i = 0; i < 3; ++i) {
        CloseHandle(handles[i]);
        handles[i] = NULL;
    }
    step = L"wait for the isolated worker";
    if (WaitForSingleObject(child.hProcess, INFINITE) != WAIT_OBJECT_0 ||
        !GetExitCodeProcess(child.hProcess, &exit_code))
        goto error;
    goto cleanup;

error:
    fail(step, GetLastError());
    if (child.hProcess) TerminateProcess(child.hProcess, 1);
cleanup:
    if (child.hThread) CloseHandle(child.hThread);
    if (child.hProcess) CloseHandle(child.hProcess);
    if (job) CloseHandle(job);
    if (attributes_ready) DeleteProcThreadAttributeList(startup.lpAttributeList);
    if (startup.lpAttributeList) HeapFree(GetProcessHeap(), 0, startup.lpAttributeList);
    for (unsigned i = 0; i < 3; ++i) if (handles[i]) CloseHandle(handles[i]);
    free(directory);
    free(command);
    return (int) exit_code;
}

int wmain(int argc, wchar_t **argv) {
    if (argc < 2) return 1;
    if (!wcscmp(argv[1], L"--remove")) {
        HRESULT hr = DeleteAppContainerProfile(profile);
        return (SUCCEEDED(hr) || hr == HRESULT_FROM_WIN32(ERROR_NOT_FOUND)) ? 0 : fail(L"remove profile", hr);
    }
    PSID sid = NULL;
    HRESULT hr = CreateAppContainerProfile(profile, L"CaptionFlow Offline inference",
                                           L"Local captions and translation without network access", NULL, 0, &sid);
    if (hr == HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS))
        hr = DeriveAppContainerSidFromAppContainerName(profile, &sid);
    if (FAILED(hr)) return fail(L"open the per-user AppContainer profile", hr);
    int result;
    if (argc == 3 && !wcscmp(argv[1], L"--grant")) {
        DWORD error = allow_installed_files(argv[2], sid);
        result = error == ERROR_SUCCESS ? 0 : fail(L"grant read access to installed assets", error);
    } else {
        result = launch(argv[1], sid);
    }
    FreeSid(sid);
    return result;
}
