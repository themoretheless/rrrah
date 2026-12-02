#include "hash_command.hpp"
#include "similar_command.hpp"
#include <iostream>
#include <iomanip>
namespace phash_app {
int show(const Arguments&a,const char*command){std::cout<<command<<" directory="<<std::quoted(a.directory.string())<<" hashSize="<<a.hashSize<<" bitsPerTable="<<a.bitsPerTable<<" threshold="<<a.threshold<<" recursive="<<a.recursive<<" dryRun="<<a.dryRun<<"\n";return 0;}
int handleHashCommand(const Arguments&a){return show(a,"hash");}
int handleSimilarCommand(const Arguments&a){return show(a,"similar");}
}
