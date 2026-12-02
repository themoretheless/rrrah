#import <Foundation/Foundation.h>
__attribute__((overloadable)) static inline id l3_to_object(void *x) { return [NSValue valueWithPointer:0]; }
int main(void){@autoreleasepool{int a=1,b=2;NSValue *x=l3_to_object((void *)&a),*y=l3_to_object((void *)&b);printf("%d %d\n",[x isEqual:y],x.pointerValue==NULL);}return 0;}
