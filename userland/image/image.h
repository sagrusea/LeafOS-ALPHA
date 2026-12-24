#ifndef LEAF_IMAGE_H
#define LEAF_IMAGE_H

#include "leafos.h"

typedef struct leaf_image leaf_image;
leafos_size_t leaf_image_max_file(void);
/* Returns a separate owned image. The input may be freed after this call. */
int leaf_image_decode(const void *input, leafos_size_t len, leaf_image **out);
int leaf_image_fit(const leaf_image *image, void *rgbx, leafos_size_t bytes,
                   leafos_size_t width, leafos_size_t height);
void leaf_image_free(leaf_image *image);

#endif
