#pragma once
#include <sys/types.h>
struct tm { int tm_year, tm_mon, tm_mday, tm_hour, tm_min, tm_sec; };
time_t time(time_t *);
struct tm *localtime(const time_t *);
