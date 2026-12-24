#include <stdint.h>
#define TCC_VERSION "0.9.27"
#define CONFIG_TCC_STATIC
#define CONFIG_TCC_ASM
#define CONFIG_TCCDIR "/usr/lib/tcc"
#define CONFIG_TCC_SYSINCLUDEPATHS "/usr/include"
#define CONFIG_TCC_LIBPATHS "/usr/lib/tcc"
#define CONFIG_TCC_CRTPREFIX "/usr/lib/tcc"
#define sscanf parse_version
int parse_version(const char *, const char *, int *, int *, int *);
