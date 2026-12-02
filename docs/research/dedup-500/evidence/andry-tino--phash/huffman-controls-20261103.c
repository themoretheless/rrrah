#include "zutil.h"
#include "inftrees.h"
#include <stdio.h>
int main(void){code table[ENOUGH],*next;unsigned short work[20];unsigned bits;int rc;unsigned short valid[]={1,1},over[]={1,1,1},incomplete[]={2,2},empty[]={0};next=table;bits=1;rc=inflate_table(CODES,valid,2,&next,&bits,work);if(rc||bits!=1||next-table!=2||table[0].val!=0||table[1].val!=1)return 1;next=table;bits=1;if(inflate_table(CODES,over,3,&next,&bits,work)!=-1)return 2;next=table;bits=2;if(inflate_table(CODES,incomplete,2,&next,&bits,work)!=-1)return 3;next=table;bits=1;if(inflate_table(CODES,empty,1,&next,&bits,work)!=0||table[0].op!=64||table[1].op!=64)return 4;puts("valid=pass oversubscribed=rejected incomplete=rejected empty=invalid_markers");return 0;}
