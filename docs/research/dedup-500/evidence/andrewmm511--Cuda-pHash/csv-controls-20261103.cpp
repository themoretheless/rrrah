#include "save_results.hpp"
int main(int argc,char**argv){phash_app::saveHashesCSV(argv[1],{"failed-a.jpg","healthy-b.jpg"},{{"hash-for-b"}},8);phash_app::saveSimilarImagesCSV(argv[2],{{"name\"quote.jpg","kept.jpg"}},4);}
