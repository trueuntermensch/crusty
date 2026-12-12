int printf(const char *, ...);
void *malloc(unsigned long);
void free(void *);
struct Node { int v; struct Node *next; };
int main(void) {
    struct Node *head = 0, *n;
    for (int i = 1; i <= 5; i++) {
        n = (struct Node *)malloc(sizeof(struct Node));
        n->v = i;
        n->next = head;
        head = n;
    }
    int sum = 0;
    for (n = head; n; n = n->next) sum += n->v;
    printf("sum=%d\n", sum);
    while (head) { n = head->next; free(head); head = n; }
    printf("freed\n");
    return 0;
}
