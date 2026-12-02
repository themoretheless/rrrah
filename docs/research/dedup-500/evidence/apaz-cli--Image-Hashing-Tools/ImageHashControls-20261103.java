import hash.*;import hash.implementations.*;import java.nio.BufferUnderflowException;
public class ImageHashControls {
 public static void main(String[] ignored)throws Exception{
  AverageHash alg=new AverageHash(8);ImageHash a=new ImageHash(alg,new byte[8]);ImageHash b=ImageHash.fromString(a.toString());
  if(a.getBits().length!=8||b.getBits().length!=64||a.equals(b))throw new AssertionError("roundtrip");
  ImageHash copy=new ImageHash(a);a.getBits()[0]=42;if(copy.getBits()[0]!=42)throw new AssertionError("alias");
  ImageHash shortHash=new ImageHash(alg,new byte[3]);boolean underflow=false;try{shortHash.bitsToLongArray();}catch(BufferUnderflowException e){underflow=true;}if(!underflow)throw new AssertionError("padding");
  ImageHash punctuation=ImageHash.fromString(":0,aHash,8,null");if(punctuation==null)throw new AssertionError();
  if(new AverageHash(8,MatchMode.NORMAL).getHashLength()!=0||new DifferenceHash(8,MatchMode.NORMAL).getHashLength()!=0)throw new AssertionError("constructor");
  System.out.println("roundtrip_bytes=8->64; copy_alias_mutated=true; three_byte_buffer_underflow=true; colon_hex_accepted=true; two_arg_aHash_dHash_lengths=0");
 }
}