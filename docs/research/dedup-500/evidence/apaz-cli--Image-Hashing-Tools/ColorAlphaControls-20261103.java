import image.implementations.*;import hash.*;import hash.implementations.*;
public class ColorAlphaControls {public static void main(String[] args){
 RGBImage colour=new RGBImage(new byte[]{10},new byte[]{20},new byte[]{30},1,1),black=new RGBImage(1,1);RGBImage diff=colour.imageDiff(black,1,1);int r=diff.getRed().getPixel(0,0),g=diff.getGreen().getPixel(0,0),b=diff.getBlue().getPixel(0,0);if(r!=10||g!=30||b!=20)throw new AssertionError();
 byte[] left=new byte[64],right=new byte[64],alpha=new byte[64];for(int y=0;y<8;y++)for(int x=0;x<8;x++){left[y*8+x]=(byte)(x<4?255:0);right[y*8+x]=(byte)(x<4?0:255);}
 RGBAImage a=new RGBAImage(left,left,left,alpha,8,8),z=new RGBAImage(right,right,right,alpha,8,8);AverageHash alg=new AverageHash(8);double d=alg.hash(a).distance(alg.hash(z));if(d!=64)throw new AssertionError(d);
 System.out.println("expected_diff_rgb=10,20,30; actual_diff_rgb="+r+","+g+","+b+"; all_zero_alpha_hidden_rgb_hash_distance="+d);
}}