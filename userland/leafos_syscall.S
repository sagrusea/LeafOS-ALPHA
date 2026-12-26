.intel_syntax noprefix

.section .text

.global leafos_get_ticks
.type leafos_get_ticks, @function
leafos_get_ticks:
    xor eax, eax
    syscall
    ret

.global leafos_exit
.type leafos_exit, @function
leafos_exit:
    mov eax, 1
    syscall
    ud2

.global leafos_yield
.type leafos_yield, @function
leafos_yield:
    mov eax, 6
    syscall
    ret

.global leafos_sleep
.type leafos_sleep, @function
leafos_sleep:
    mov eax, 7
    syscall
    ret

.global leafos_spawn
.type leafos_spawn, @function
leafos_spawn:
    mov eax, 8
    syscall
    ret

.global leafos_wait
.type leafos_wait, @function
leafos_wait:
    mov eax, 9
    syscall
    ret

.global leafos_wallpaper
.type leafos_wallpaper, @function
leafos_wallpaper:
    mov eax, 68
    syscall
    ret

.global leafos_spawn_detached
.type leafos_spawn_detached, @function
leafos_spawn_detached:
    xor r8d, r8d
    mov r10, rcx
    mov eax, 69
    syscall
    ret

.global leafos_spawn_with_arguments
.type leafos_spawn_with_arguments, @function
leafos_spawn_with_arguments:
    xor r8d, r8d
    jmp leafos_spawn_with_arguments_common

.global leafos_spawn_with_arguments_and_fd_closes
.type leafos_spawn_with_arguments_and_fd_closes, @function
leafos_spawn_with_arguments_and_fd_closes:
leafos_spawn_with_arguments_common:
    mov r10, rcx
    mov eax, 10
    syscall
    ret

.global leafos_fd_try_read
.type leafos_fd_try_read, @function
leafos_fd_try_read:
    mov eax, 52
    syscall
    ret

.global leafos_fd_try_write
.type leafos_fd_try_write, @function
leafos_fd_try_write:
    mov eax, 53
    syscall
    ret

.global leafos_fd_read
.type leafos_fd_read, @function
leafos_fd_read:
    mov eax, 11
    syscall
    ret

.global leafos_fd_write
.type leafos_fd_write, @function
leafos_fd_write:
    mov eax, 12
    syscall
    ret

.global leafos_pipe
.type leafos_pipe, @function
leafos_pipe:
    mov eax, 13
    syscall
    ret

.global leafos_close
.type leafos_close, @function
leafos_close:
    mov eax, 14
    syscall
    ret

.global leafos_dup2
.type leafos_dup2, @function
leafos_dup2:
    mov eax, 15
    syscall
    ret

.global leafos_write
.type leafos_write, @function
leafos_write:
    mov eax, 2
    syscall
    ret

.global leafos_read
.type leafos_read, @function
leafos_read:
    mov eax, 3
    syscall
    ret

.global leafos_read_file
.type leafos_read_file, @function
leafos_read_file:
    mov r10, rcx
    mov eax, 4
    syscall
    ret

.global leafos_write_file
.type leafos_write_file, @function
leafos_write_file:
    mov r10, rcx
    mov eax, 5
    syscall
    ret

.global leafos_list_dir
.type leafos_list_dir, @function
leafos_list_dir:
    mov r10, rcx
    mov eax, 16
    syscall
    ret

.global leafos_gui_create_window
.type leafos_gui_create_window, @function
leafos_gui_create_window:
    mov r10, rcx
    mov eax, 17
    syscall
    ret

.global leafos_gui_poll_event
.type leafos_gui_poll_event, @function
leafos_gui_poll_event:
    mov eax, 18
    syscall
    ret

.global leafos_gui_close_window
.type leafos_gui_close_window, @function
leafos_gui_close_window:
    mov eax, 19
    syscall
    ret

.global leafos_gui_frame
.type leafos_gui_frame, @function
leafos_gui_frame:
    mov eax, 50
    syscall
    ret

.global leafos_gui_draw_rect
.type leafos_gui_draw_rect, @function
leafos_gui_draw_rect:
    mov r10, rcx
    mov eax, 20
    syscall
    ret

.global leafos_gui_draw_text
.type leafos_gui_draw_text, @function
leafos_gui_draw_text:
    mov r10, rcx
    mov eax, 21
    syscall
    ret

.global leafos_gui_draw_text_rows
.type leafos_gui_draw_text_rows, @function
leafos_gui_draw_text_rows:
    mov eax, 27
    syscall
    ret

.global leafos_task_list
.type leafos_task_list, @function
leafos_task_list:
    mov eax, 28
    syscall
    ret

.global leafos_open
.type leafos_open, @function
leafos_open:
    mov eax, 29
    syscall
    ret

.global leafos_seek
.type leafos_seek, @function
leafos_seek:
    mov eax, 30
    syscall
    ret

.global leafos_mkdir
.type leafos_mkdir, @function
leafos_mkdir:
    mov eax, 22
    syscall
    ret

.global leafos_remove
.type leafos_remove, @function
leafos_remove:
    mov eax, 23
    syscall
    ret

.global leafos_kill
.type leafos_kill, @function
leafos_kill:
    mov eax, 24
    syscall
    ret

.global leafos_hwinfo
.type leafos_hwinfo, @function
leafos_hwinfo:
    mov eax, 49
    syscall
    ret

.global leafos_sysinfo
.type leafos_sysinfo, @function
leafos_sysinfo:
    mov eax, 25
    syscall
    ret

.global leafos_shutdown
.type leafos_shutdown, @function
leafos_shutdown:
    mov eax, 26
    syscall
    ud2

.global leafos_mmap
.type leafos_mmap, @function
leafos_mmap:
    mov r10, rcx
    mov eax, 31
    syscall
    ret

.global leafos_munmap
.type leafos_munmap, @function
leafos_munmap:
    mov eax, 32
    syscall
    ret

.global leafos_memory_limit
.type leafos_memory_limit, @function
leafos_memory_limit:
    mov eax, 33
    syscall
    ret

.global leafos_surface_create
.type leafos_surface_create, @function
leafos_surface_create:
    mov r10, rcx
    mov eax, 34
    syscall
    ret

.global leafos_surface_present
.type leafos_surface_present, @function
leafos_surface_present:
    mov r10, rcx
    mov eax, 35
    syscall
    ret

.global leafos_surface_destroy
.type leafos_surface_destroy, @function
leafos_surface_destroy:
    mov eax, 36
    syscall
    ret

.global leafos_stat
.type leafos_stat, @function
leafos_stat:
    mov r10, rcx
    mov eax, 37
    syscall
    ret

.global leafos_fstat
.type leafos_fstat, @function
leafos_fstat:
    mov eax, 38
    syscall
    ret

.global leafos_chdir
.type leafos_chdir, @function
leafos_chdir:
    mov eax, 39
    syscall
    ret

.global leafos_getcwd
.type leafos_getcwd, @function
leafos_getcwd:
    mov eax, 40
    syscall
    ret

.global leafos_rename
.type leafos_rename, @function
leafos_rename:
    mov r10, rcx
    mov eax, 41
    syscall
    ret

.global leafos_sync
.type leafos_sync, @function
leafos_sync:
    mov eax, 42
    syscall
    ret

.global leafos_clock_gettime
.type leafos_clock_gettime, @function
leafos_clock_gettime:
    mov eax, 43
    syscall
    ret

.global leafos_gettimeofday
.type leafos_gettimeofday, @function
leafos_gettimeofday:
    mov eax, 44
    syscall
    ret

.global leafos_mprotect
.type leafos_mprotect, @function
leafos_mprotect:
    mov eax, 45
    syscall
    ret

.global leafos_getrandom
.type leafos_getrandom, @function
leafos_getrandom:
    mov eax, 46
    syscall
    ret

.global leafos_chmod
.type leafos_chmod, @function
leafos_chmod:
    mov eax, 47
    syscall
    ret

.global leafos_audio_write
.type leafos_audio_write, @function
leafos_audio_write:
    mov eax, 51
    syscall
    ret

.global leafos_umask
.type leafos_umask, @function
leafos_umask:
    mov eax, 48
    syscall
    ret

.macro net_call name, number
.global \name
.type \name, @function
\name:
    mov eax, \number
    syscall
    ret
.endm

net_call leafos_socket, 54
net_call leafos_connect, 55
net_call leafos_bind, 56
net_call leafos_listen, 57
net_call leafos_accept, 58
net_call leafos_net_info, 59
net_call leafos_ping, 60
net_call leafos_net_config, 61
net_call leafos_resolve, 62
net_call leafos_dns_server, 63
net_call leafos_perf_sample, 64
net_call leafos_clipboard_set, 65
net_call leafos_clipboard_get, 66

.global leafos_clipboard_get_versioned
.type leafos_clipboard_get_versioned, @function
.global leafos_clipboard_get_sized
.type leafos_clipboard_get_sized, @function
leafos_clipboard_get_sized:
leafos_clipboard_get_versioned:
    mov r10, rcx
    mov eax, 67
    syscall
    ret
