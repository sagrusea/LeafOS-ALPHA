#include "leafos.h"

/* Block header for free/allocated blocks */
typedef struct block_header {
    leafos_size_t size;          /* Size of the block including header */
    struct block_header *next;   /* Next block in free list */
    struct block_header *prev;   /* Previous block in free list */
    int free;                    /* 1 if free, 0 if allocated */
    int magic;                   /* Magic number for validation */
} block_header_t;

#define BLOCK_MAGIC 0x424C4F43  /* "BLOC" */
#define HEADER_SIZE sizeof(block_header_t)
#define ALIGNMENT 16
#define MIN_BLOCK_SIZE (HEADER_SIZE + ALIGNMENT)

/* Align size to 16 bytes */
static inline leafos_size_t align_up(leafos_size_t size) {
    return (size + ALIGNMENT - 1) & ~(ALIGNMENT - 1);
}

/* Align pointer to 16 bytes */
static inline void *align_ptr(void *ptr) {
    return (void *)(((leafos_size_t)ptr + ALIGNMENT - 1) & ~(ALIGNMENT - 1));
}

/* Free list head */
static block_header_t *free_list = NULL;

/* Get the block header from a user pointer */
static inline block_header_t *get_header(void *ptr) {
    return (block_header_t *)((char *)ptr - HEADER_SIZE);
}

/* Get the user pointer from a block header */
static inline void *get_user_ptr(block_header_t *header) {
    return (char *)header + HEADER_SIZE;
}

/* Check if a block header is valid */
static inline int is_valid_header(block_header_t *header) {
    return header && header->magic == BLOCK_MAGIC;
}

/* Add a block to the free list */
static void add_to_free_list(block_header_t *block) {
    block->next = free_list;
    block->prev = NULL;
    if (free_list) {
        free_list->prev = block;
    }
    free_list = block;
}

/* Remove a block from the free list */
static void remove_from_free_list(block_header_t *block) {
    if (block->prev) {
        block->prev->next = block->next;
    } else {
        free_list = block->next;
    }
    if (block->next) {
        block->next->prev = block->prev;
    }
    block->next = NULL;
    block->prev = NULL;
}

/* Coalesce adjacent free blocks */
static block_header_t *coalesce(block_header_t *block) {
    /* Try to coalesce with next block */
    block_header_t *next = (block_header_t *)((char *)block + block->size);
    if ((char *)next < (char *)block + block->size + 4096 && /* sanity check */
        is_valid_header(next) && next->free) {
        remove_from_free_list(next);
        block->size += next->size;
    }

    /* Try to coalesce with previous block */
    block_header_t *prev = block->prev;
    if (prev && is_valid_header(prev) && prev->free) {
        /* Check if prev is actually adjacent */
        if ((char *)prev + prev->size == (char *)block) {
            remove_from_free_list(prev);
            prev->size += block->size;
            block = prev;
        }
    }

    return block;
}

/* Split a block if it's large enough */
static block_header_t *split_block(block_header_t *block, leafos_size_t size) {
    leafos_size_t remaining = block->size - size;
    if (remaining >= MIN_BLOCK_SIZE) {
        block_header_t *new_block = (block_header_t *)((char *)block + size);
        new_block->size = remaining;
        new_block->free = 1;
        new_block->magic = BLOCK_MAGIC;
        new_block->next = NULL;
        new_block->prev = NULL;
        block->size = size;
        add_to_free_list(new_block);
    }
    return block;
}

/* Request more memory from the kernel */
static block_header_t *request_memory(leafos_size_t size) {
    leafos_size_t total_size = align_up(size + HEADER_SIZE);
    leafos_size_t pages = (total_size + 4095) & ~4095;
    
    void *addr = leafos_mmap(NULL, pages, LEAFOS_PROT_READ | LEAFOS_PROT_WRITE,
                             LEAFOS_MAP_PRIVATE | LEAFOS_MAP_ANONYMOUS, -1, 0);
    
    if (addr == (void *)-1 || addr == NULL) {
        return NULL;
    }

    block_header_t *block = (block_header_t *)addr;
    block->size = pages;
    block->free = 1;
    block->magic = BLOCK_MAGIC;
    block->next = NULL;
    block->prev = NULL;

    add_to_free_list(block);
    return block;
}

/* Find a suitable free block */
static block_header_t *find_free_block(leafos_size_t size) {
    block_header_t *current = free_list;
    block_header_t *best = NULL;
    leafos_size_t best_size = (leafos_size_t)-1;

    while (current) {
        if (current->free && current->size >= size) {
            if (current->size < best_size) {
                best = current;
                best_size = current->size;
                if (best_size == size) {
                    break;  /* Perfect fit */
                }
            }
        }
        current = current->next;
    }

    return best;
}

void *leafos_malloc(leafos_size_t size) {
    if (size == 0) {
        return NULL;
    }

    leafos_size_t aligned_size = align_up(size);
    leafos_size_t total_size = aligned_size + HEADER_SIZE;
    total_size = align_up(total_size);

    block_header_t *block = find_free_block(total_size);
    
    if (!block) {
        block = request_memory(total_size);
        if (!block) {
            return NULL;
        }
        block = find_free_block(total_size);
        if (!block) {
            return NULL;
        }
    }

    remove_from_free_list(block);
    block = split_block(block, total_size);
    block->free = 0;
    
    return get_user_ptr(block);
}

void leafos_free(void *ptr) {
    if (!ptr) {
        return;
    }

    block_header_t *block = get_header(ptr);
    
    if (!is_valid_header(block) || block->free) {
        return;  /* Invalid or double free */
    }

    block->free = 1;
    block = coalesce(block);
    add_to_free_list(block);
}

void *leafos_realloc(void *ptr, leafos_size_t size) {
    if (!ptr) {
        return leafos_malloc(size);
    }

    if (size == 0) {
        leafos_free(ptr);
        return NULL;
    }

    block_header_t *block = get_header(ptr);
    
    if (!is_valid_header(block) || block->free) {
        return NULL;  /* Invalid pointer */
    }

    leafos_size_t aligned_size = align_up(size);
    leafos_size_t total_size = aligned_size + HEADER_SIZE;
    total_size = align_up(total_size);

    if (block->size >= total_size) {
        /* Current block is large enough, potentially split it */
        block = split_block(block, total_size);
        return get_user_ptr(block);
    }

    /* Need to allocate a new block */
    void *new_ptr = leafos_malloc(size);
    if (!new_ptr) {
        return NULL;
    }

    /* Copy data from old block to new block */
    leafos_size_t copy_size = block->size - HEADER_SIZE;
    if (copy_size > size) {
        copy_size = size;
    }
    
    char *src = (char *)ptr;
    char *dst = (char *)new_ptr;
    for (leafos_size_t i = 0; i < copy_size; i++) {
        dst[i] = src[i];
    }

    leafos_free(ptr);
    return new_ptr;
}