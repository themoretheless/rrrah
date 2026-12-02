import hash.*;import hash.implementations.*;import hashstore.*;import java.util.*;import java.io.*;
public class StoreControls {
 static ImageHash h(AverageHash a,int bits,String source){byte[] data=new byte[8];for(int i=0;i<bits;i++)data[i/8]|=(byte)(1<<(i%8));return new ImageHash(a,data,source);}
 public static void main(String[] args)throws Exception{
  AverageHash alg=new AverageHash(8);ImageHash q=h(alg,0,"query"),a=h(alg,1,"one"),b=h(alg,2,"two");ListHashStore list=new ListHashStore();list.storeAll(Arrays.asList(a,b));
  if(list.NN(q)!=q||list.kNN(q,2).stream().anyMatch(x->x!=q)||list.allWithinDistance(q,2).stream().anyMatch(x->x!=q))throw new AssertionError("query substituted");
  try(LinearHashStore disk=new LinearHashStore(new File(args[0],"owned.txt"))){disk.storeAll(Arrays.asList(a,b,h(alg,3,"three")));if(disk.kNN(q,3).size()!=1)throw new AssertionError("premature pruning");}
  try(LinearHashStore disk=new LinearHashStore(new File(args[0],"append.txt"))){disk.store(a);disk.findMatches(MatchMode.EXACT);disk.storeAll(Arrays.asList(b));if(disk.toList().size()!=1)throw new AssertionError("dropped append");}
  boolean missing=false;try{Class.forName("vptree.VPTree");}catch(UnsatisfiedLinkError e){missing=true;}if(!missing)throw new AssertionError("unexpected native availability");
  System.out.println("list_NN_kNN_radius_return_query=true; disk_k3_returns=1; storeAll_after_findMatches_dropped=true; JVPTree_native_missing=true");
 }
}