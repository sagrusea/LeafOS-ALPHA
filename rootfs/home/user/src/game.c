#include <stdio.h>
#include <stdint.h>

#define W 12
#define H 8
#define NUM_LEVELS 3

/* '#' wall, ' ' floor, '.' goal, '$' box, '*' box on goal, '@' player, '+' player on goal */
static const char *LEVELS[NUM_LEVELS][H] = {
    {
        "############",
        "#          #",
        "#  @ $  .  #",
        "#          #",
        "#   $  .   #",
        "#    ###   #",
        "#          #",
        "############"
    },
    {
        "############",
        "#   #      #",
        "# @ $  . # #",
        "#  ##$##   #",
        "#   .  $ . #",
        "#      #   #",
        "#          #",
        "############"
    },
    {
        "############",
        "# .      . #",
        "#  $ ## $  #",
        "#   @  #   #",
        "#  $ ## $  #",
        "# .      . #",
        "#          #",
        "############"
    }
};

static char board[H][W];
static int level = 0;
static int px = 0, py = 0;
static int moves = 0, pushes = 0;

static void load_level(int idx) {
    level = idx;
    moves = 0;
    pushes = 0;
    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            char c = LEVELS[idx][y][x];
            board[y][x] = c;
            if (c == '@' || c == '+') {
                px = x;
                py = y;
            }
        }
    }
}

static int is_solved(void) {
    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            if (board[y][x] == '$') return 0;
        }
    }
    return 1;
}

static void draw(const char *msg) {
    /* Cursor home + erase to EOL on header/status lines */
    printf("\x1b[H");
    printf("\x1b[1;36mPUSHBOX\x1b[0m  Level %d/%d  |  Moves: %d  |  Pushes: %d\x1b[K\n",
           level + 1, NUM_LEVELS, moves, pushes);
    printf("--------------------------------------------\x1b[K\n");

    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            char c = board[y][x];
            if (c == '#')      printf("\x1b[90m#\x1b[0m");
            else if (c == '@') printf("\x1b[1;36m@\x1b[0m");
            else if (c == '+') printf("\x1b[1;32m@\x1b[0m");
            else if (c == '$') printf("\x1b[1;33m$\x1b[0m");
            else if (c == '*') printf("\x1b[1;32m*\x1b[0m");
            else if (c == '.') printf("\x1b[35m.\x1b[0m");
            else               putchar(' ');
        }
        printf("\x1b[K\n");
    }

    printf("--------------------------------------------\x1b[K\n");
    printf("[wasd move | r reset | n skip | q quit] %s\x1b[K\n> \x1b[K", msg ? msg : "");
    fflush(stdout);
}

static void move_player(int dx, int dy, const char **msg) {
    int nx = px + dx, ny = py + dy;
    if (nx < 0 || nx >= W || ny < 0 || ny >= H) return;

    char dst = board[ny][nx];
    if (dst == '#') {
        *msg = "Wall.";
        return;
    }

    if (dst == '$' || dst == '*') {
        int bx = nx + dx, by = ny + dy;
        if (bx < 0 || bx >= W || by < 0 || by >= H) return;
        char bdst = board[by][bx];
        if (bdst != ' ' && bdst != '.') {
            *msg = "Blocked.";
            return;
        }
        board[by][bx] = (bdst == '.') ? '*' : '$';
        dst = (dst == '*') ? '.' : ' ';
        pushes++;
    }

    board[py][px] = (board[py][px] == '+') ? '.' : ' ';
    board[ny][nx] = (dst == '.') ? '+' : '@';
    px = nx;
    py = ny;
    moves++;
}

int main(void) {
    /* Clear screen once and hide cursor */
    printf("\x1b[2J\x1b[H\x1b[?25l");
    fflush(stdout);

    load_level(0);
    const char *msg = "Push all $ onto .";

    while (1) {
        draw(msg);
        msg = "";

        int c = getchar();
        while (c == '\n' || c == '\r') c = getchar();
        if (c == EOF || c == 'q' || c == 'Q') break;

        if (c == 'r' || c == 'R') {
            load_level(level);
            msg = "Level reset.";
            continue;
        }
        if (c == 'n' || c == 'N') {
            if (level + 1 < NUM_LEVELS) {
                load_level(level + 1);
                msg = "Skipped to next level.";
            } else {
                msg = "Already on last level.";
            }
            continue;
        }

        if (c == 'w' || c == 'W') move_player(0, -1, &msg);
        else if (c == 's' || c == 'S') move_player(0, 1, &msg);
        else if (c == 'a' || c == 'A') move_player(-1, 0, &msg);
        else if (c == 'd' || c == 'D') move_player(1, 0, &msg);

        if (is_solved()) {
            draw("CLEARED!");
            if (level + 1 < NUM_LEVELS) {
                printf("\n\x1b[1;32mLevel cleared!\x1b[0m Press any key for next...\x1b[K");
                fflush(stdout);
                int k = getchar();
                while (k == '\n' || k == '\r') k = getchar();
                load_level(level + 1);
                printf("\x1b[2J");
                msg = "Next level!";
            } else {
                printf("\n\x1b[1;32mALL 3 LEVELS CLEARED!\x1b[0m\n");
                break;
            }
        }
    }

    /* Restore cursor on exit */
    printf("\x1b[?25h\x1b[0m\n");
    fflush(stdout);
    return 0;
}
