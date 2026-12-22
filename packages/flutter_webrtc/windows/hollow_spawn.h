#ifndef HOLLOW_SPAWN_H_
#define HOLLOW_SPAWN_H_

#include <windows.h>

#include <string>

namespace flutter_webrtc_plugin {

// Starts `command_line` without a window, handing the child ONLY its own ends
// of our pipes (either may be null). A plain bInheritHandles=TRUE gives a child
// every inheritable handle of the process, so one helper could hold another's
// pipe end and its end of file would never come (#214).
//
// `in` and `out` are taken over: closed on return, whatever the result. With
// `job`, the child is inside it before its first instruction.
bool SpawnHelper(const std::wstring& command_line, HANDLE in, HANDLE out,
                 HANDLE job, PROCESS_INFORMATION* process);

// A pipe none of whose ends a child inherits by itself.
bool MakePrivatePipe(HANDLE* read_end, HANDLE* write_end);

}  // namespace flutter_webrtc_plugin

#endif  // HOLLOW_SPAWN_H_
