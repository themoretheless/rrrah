import hash.*;import hash.implementations.*;import image.implementations.*;
public class DHashGradientControls {public static void main(String[] args){
 byte[] increasing=new byte[64],decreasing=new byte[64];for(int y=0;y<8;y++)for(int x=0;x<8;x++){increasing[y*8+x]=(byte)(x*30);decreasing[y*8+x]=(byte)((7-x)*30);}
 DifferenceHash alg=new DifferenceHash(8);GreyscaleImage a=new GreyscaleImage(increasing,8,8),b=new GreyscaleImage(decreasing,8,8);
 byte[] resampled=a.resizeBilinear(8,8).getPixels();int expected=0;for(int y=0;y<8;y++)for(int x=1;x<8;x++)if((resampled[y*8+x]&255)>(resampled[y*8+x-1]&255))expected++;
 ImageHash h=alg.hash(a),other=alg.hash(b);int actual=0;for(byte v:h.getBits())actual+=Integer.bitCount(v&255);
 if(expected!=56||actual!=48||alg.getHashLength()!=64)throw new AssertionError(expected+"/"+actual);
 System.out.println("declared_bits="+alg.getHashLength()+";adjacent_gradient_ones="+expected+";stored_ones="+actual+";distance="+h.distance(other));
}}