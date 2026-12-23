#include <stdio.h>

__attribute__((noinline)) int recurse(int n) {
    return n ? recurse(n - 1) + 1 : 1770;
}

int main(void) {
    printf("%d\n", recurse(7));
}
