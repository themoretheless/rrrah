#include "arguments.hpp"
#include <iostream>
int main(int argc,char**argv){using namespace phash_app;RawArguments raw;raw.directory=argv[1];raw.freqFactor=10;raw.bitsPerTable=65;raw.threshold=0;try{Arguments a(raw,Arguments::Command::Similar);std::cout<<a.freqFactor<<" "<<a.bitsPerTable<<" "<<a.threshold<<"\n";}catch(const std::exception&e){std::cout<<e.what()<<"\n";}raw.batchSize=0;try{Arguments a(raw,Arguments::Command::Similar);std::cout<<"zero accepted\n";}catch(const std::exception&e){std::cout<<"zero rejected\n";}}
