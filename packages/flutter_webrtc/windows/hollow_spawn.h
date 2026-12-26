#ifndef HOLLOW_SPAWN_H_
#define HOLLOW_SPAWN_H_

#include <windows.h>

#include <string>

namespace flutter_webrtc_plugin {

// Starts `command_line` without a window, handing the child ONLY its own ends
// of our pipes (any may be null; without an `err` it writes to our stderr). A plain bInheritHandles=TRUE gives a child
// every inheritable handle of the process, so one helper could hold another's
// pipe end and its end of file would never come (#214).
//
// `in`, `out` and `err` are taken over: closed on return, whatever the result. With
// `job`, the child is inside it before its first instruction.
bool SpawnHelper(const std::wstring& command_line, HANDLE in, HANDLE out,
                 HANDLE err, HANDLE job, PROCESS_INFORMATION* process);

// A pipe none of whose ends a child inherits by itself. `size` = what it holds
// before a writer waits; 0 leaves it to the system (4 KB as a rule).
bool MakePrivatePipe(HANDLE* read_end, HANDLE* write_end, DWORD size = 0);

}  // namespace flutter_webrtc_plugin

#endif  // HOLLOW_SPAWN_H_
