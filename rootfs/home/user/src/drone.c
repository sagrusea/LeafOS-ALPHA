#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>

#define W 36
#define H 14
#define MAX_ENEMIES 10
#define MAX_ITEMS 10
#define SAVE_FILE "raider.sav"

typedef struct {
    int x, y;
    int hp;
    int stunned;
    int alive;
    char kind; /* 'D' = drone, 'T' = turret */
} Enemy;

typedef struct {
    int x, y;
    int active;
    char kind; /* '$' = cell, '+' = med, 'S' = shield */
} Item;

typedef struct {
    int sector;
    int max_sector;
    int px, py;
    int hp, max_hp;
    int shield;
    int energy;
    int score, best;
    uint32_t rng;
    Enemy enemies[MAX_ENEMIES];
    Item items[MAX_ITEMS];
    int exit_x, exit_y;
} GameState;

static GameState g;
static char walls[H][W + 1];

static uint32_t rng_next(void) {
    uint32_t x = g.rng;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    g.rng = x ? x : 0x9E3779B9u;
    return g.rng;
}

static int rng_range(int lo, int hi) {
    if (hi <= lo) return lo;
    return lo + (int)(rng_next() % (uint32_t)(hi - lo + 1));
}

static int abs_i(int v) { return v < 0 ? -v : v; }

static int enemy_at(int x, int y) {
    for (int i = 0; i < MAX_ENEMIES; i++) {
        if (g.enemies[i].alive && g.enemies[i].x == x && g.enemies[i].y == y) return i;
    }
    return -1;
}

static int item_at(int x, int y) {
    for (int i = 0; i < MAX_ITEMS; i++) {
        if (g.items[i].active && g.items[i].x == x && g.items[i].y == y) return i;
    }
    return -1;
}

static void save_best_only(void) {
    FILE *f = fopen("raider.hi", "wb");
    if (!f) return;
    fwrite(&g.best, sizeof(g.best), 1, f);
    fclose(f);
}

static void load_best_only(void) {
    FILE *f = fopen("raider.hi", "rb");
    if (!f) return;
    int b = 0;
    if (fread(&b, sizeof(b), 1, f) == 1 && b > g.best) g.best = b;
    fclose(f);
}

static int save_game(void) {
    FILE *f = fopen(SAVE_FILE, "wb");
    if (!f) return 0;
    size_t ok = fwrite(&g, sizeof(g), 1, f);
    fclose(f);
    save_best_only();
    return ok == 1;
}

static int load_game(void) {
    FILE *f = fopen(SAVE_FILE, "rb");
    if (!f) return 0;
    GameState tmp;
    size_t ok = fread(&tmp, sizeof(tmp), 1, f);
    fclose(f);
    if (ok != 1) return 0;
    int keep_best = g.best > tmp.best ? g.best : tmp.best;
    g = tmp;
    g.best = keep_best;
    return 1;
}

static void build_sector(int sec) {
    g.sector = sec;
    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            walls[y][x] = (x == 0 || y == 0 || x == W - 1 || y == H - 1) ? '#' : '.';
        }
        walls[y][W] = '\0';
    }

    /* Internal cover pillars / walls */
    int pillars = 5 + sec * 2;
    for (int i = 0; i < pillars; i++) {
        int px = rng_range(3, W - 4);
        int py = rng_range(2, H - 3);
        walls[py][px] = '#';
        if (i % 2 == 0 && px + 1 < W - 2) walls[py][px + 1] = '#';
    }

    g.px = 2;
    g.py = H / 2;
    walls[g.py][g.px] = '.';

    g.exit_x = W - 3;
    g.exit_y = H / 2;
    walls[g.exit_y][g.exit_x] = '.';

    for (int i = 0; i < MAX_ITEMS; i++) g.items[i].active = 0;
    for (int i = 0; i < MAX_ITEMS; i++) {
        int x = rng_range(2, W - 3);
        int y = rng_range(1, H - 2);
        if (walls[y][x] == '.' && !(x == g.px && y == g.py) && !(x == g.exit_x && y == g.exit_y)) {
            g.items[i].x = x;
            g.items[i].y = y;
            g.items[i].active = 1;
            int r = i % 3;
            g.items[i].kind = (r == 0) ? '$' : (r == 1 ? '+' : 'S');
        }
    }

    int ecount = 4 + sec;
    if (ecount > MAX_ENEMIES) ecount = MAX_ENEMIES;
    for (int i = 0; i < MAX_ENEMIES; i++) g.enemies[i].alive = 0;
    for (int i = 0; i < ecount; i++) {
        int x = rng_range(8, W - 3);
        int y = rng_range(1, H - 2);
        if (walls[y][x] == '.' && !(x == g.px && y == g.py) && !(x == g.exit_x && y == g.exit_y)) {
            g.enemies[i].x = x;
            g.enemies[i].y = y;
            g.enemies[i].alive = 1;
            g.enemies[i].stunned = 0;
            g.enemies[i].kind = (i % 3 == 0) ? 'T' : 'D';
            g.enemies[i].hp = (g.enemies[i].kind == 'T') ? 4 + sec : 2 + sec;
        }
    }
}

static void apply_damage(int dmg, const char *src, char *log, size_t log_sz) {
    if (dmg <= 0) return;
    if (g.shield > 0) {
        int absorbed = g.shield < dmg ? g.shield : dmg;
        g.shield -= absorbed;
        dmg -= absorbed;
    }
    g.hp -= dmg;
    if (g.hp < 0) g.hp = 0;
    snprintf(log, log_sz, "%s hit you for %d!", src, dmg);
}

static void step_enemies(char *log, size_t log_sz) {
    for (int i = 0; i < MAX_ENEMIES; i++) {
        Enemy *e = &g.enemies[i];
        if (!e->alive) continue;
        if (e->stunned > 0) {
            e->stunned--;
            continue;
        }

        int dx = g.px - e->x;
        int dy = g.py - e->y;
        int dist = abs_i(dx) + abs_i(dy);

        if (e->kind == 'T') {
            if (dist <= 4) {
                apply_damage(1 + g.sector / 2, "Turret", log, log_sz);
            }
            continue;
        }

        if (dist == 1) {
            apply_damage(1 + g.sector / 2, "Drone", log, log_sz);
            continue;
        }

        if (dist <= 9) {
            int nx = e->x;
            int ny = e->y;
            if (abs_i(dx) >= abs_i(dy)) nx += (dx > 0) ? 1 : -1;
            else ny += (dy > 0) ? 1 : -1;

            if (walls[ny][nx] == '.' && !(nx == g.px && ny == g.py) && enemy_at(nx, ny) < 0) {
                e->x = nx;
                e->y = ny;
            }
        }
    }
}

static void render(const char *msg) {
    char frame[(W + 2) * (H + 2) + 256];
    int pos = 0;

    pos += snprintf(frame + pos, sizeof(frame) - (size_t)pos,
        "\nSEC %d/%d | HP %d/%d | SHD %d | NRG %d | SCORE %d (BEST %d)\n",
        g.sector, g.max_sector, g.hp, g.max_hp, g.shield, g.energy, g.score, g.best);

    for (int y = 0; y < H; y++) {
        for (int x = 0; x < W; x++) {
            char ch = walls[y][x];
            if (x == g.exit_x && y == g.exit_y) ch = 'X';
            int ii = item_at(x, y);
            if (ii >= 0) ch = g.items[ii].kind;
            int ei = enemy_at(x, y);
            if (ei >= 0) ch = g.enemies[ei].stunned ? 'd' : g.enemies[ei].kind;
            if (x == g.px && y == g.py) ch = '@';
            frame[pos++] = ch;
        }
        frame[pos++] = '\n';
    }

    snprintf(frame + pos, sizeof(frame) - (size_t)pos,
        "[wasd move/attack  e EMP(2 NRG)  z wait  v save  l load  q quit] %s\n> ",
        msg ? msg : "");

    fputs(frame, stdout);
    fflush(stdout);
}

int main(int argc, char **argv) {
    int marker = 0;
    uintptr_t salt = (uintptr_t)&marker ^ (uintptr_t)argv ^ (uintptr_t)argc;

    g.sector = 1;
    g.max_sector = 4;
    g.max_hp = 16;
    g.hp = 16;
    g.shield = 2;
    g.energy = 6;
    g.score = 0;
    g.best = 0;
    g.rng = 0x517CC1B7u ^ (uint32_t)(salt ^ (salt >> 32));
    if (argc > 1) g.rng ^= (uint32_t)atoi(argv[1]) * 2654435761u;
    if (argc > 2) g.max_sector = atoi(argv[2]) > 0 ? atoi(argv[2]) : 4;

    load_best_only();
    build_sector(1);

    char msg[128] = "Reach X to extract.";
    while (g.hp > 0) {
        render(msg);
        msg[0] = '\0';

        int c = getchar();
        while (c == '\n' || c == '\r') c = getchar();
        if (c == EOF || c == 'q' || c == 'Q') break;

        if (c == 'v') {
            snprintf(msg, sizeof(msg), save_game() ? "Saved to %s." : "Save failed.", SAVE_FILE);
            continue;
        }
        if (c == 'l') {
            snprintf(msg, sizeof(msg), load_game() ? "Loaded %s." : "Load failed.", SAVE_FILE);
            continue;
        }
        if (c == 'e') {
            if (g.energy < 2) {
                snprintf(msg, sizeof(msg), "Not enough NRG.");
                continue;
            }
            g.energy -= 2;
            int hits = 0;
            for (int i = 0; i < MAX_ENEMIES; i++) {
                Enemy *e = &g.enemies[i];
                if (!e->alive) continue;
                if (abs_i(e->x - g.px) <= 2 && abs_i(e->y - g.py) <= 2) {
                    e->hp -= 2;
                    e->stunned = 2;
                    hits++;
                    if (e->hp <= 0) {
                        e->alive = 0;
                        g.score += 30;
                    }
                }
            }
            snprintf(msg, sizeof(msg), "EMP hit %d unit(s).", hits);
            step_enemies(msg, sizeof(msg));
            continue;
        }

        int nx = g.px, ny = g.py;
        if (c == 'w' || c == 'W') ny--;
        else if (c == 's' || c == 'S') ny++;
        else if (c == 'a' || c == 'A') nx--;
        else if (c == 'd' || c == 'D') nx++;
        else if (c == 'z' || c == 'Z') {
            step_enemies(msg, sizeof(msg));
            continue;
        } else {
            continue;
        }

        if (walls[ny][nx] == '#') {
            snprintf(msg, sizeof(msg), "Blocked.");
            continue;
        }

        int ei = enemy_at(nx, ny);
        if (ei >= 0) {
            Enemy *e = &g.enemies[ei];
            e->hp -= 3;
            if (e->hp <= 0) {
                e->alive = 0;
                g.score += 35;
                snprintf(msg, sizeof(msg), "Destroyed %c!", e->kind);
            } else {
                snprintf(msg, sizeof(msg), "Hit %c (hp %d).", e->kind, e->hp);
            }
        } else {
            g.px = nx;
            g.py = ny;
            int ii = item_at(nx, ny);
            if (ii >= 0) {
                char k = g.items[ii].kind;
                g.items[ii].active = 0;
                if (k == '$') { g.score += 20; g.energy += 2; snprintf(msg, sizeof(msg), "+20 score, +2 NRG"); }
                else if (k == '+') { g.hp += 6; if (g.hp > g.max_hp) g.hp = g.max_hp; snprintf(msg, sizeof(msg), "+6 HP"); }
                else if (k == 'S') { g.shield += 3; snprintf(msg, sizeof(msg), "+3 shield"); }
            }
            if (g.px == g.exit_x && g.py == g.exit_y) {
                g.score += 100 * g.sector;
                if (g.score > g.best) g.best = g.score;
                if (g.sector >= g.max_sector) {
                    save_best_only();
                    printf("\nEXTRACTED! Final score: %d\n", g.score);
                    return 0;
                }
                build_sector(g.sector + 1);
                snprintf(msg, sizeof(msg), "Warped to sector %d.", g.sector);
                continue;
            }
        }

        step_enemies(msg, sizeof(msg));
        if (g.score > g.best) g.best = g.score;
    }

    save_best_only();
    printf("\nRun over. Score: %d | Best: %d\n", g.score, g.best);
    return g.hp > 0 ? 0 : 1;
}
