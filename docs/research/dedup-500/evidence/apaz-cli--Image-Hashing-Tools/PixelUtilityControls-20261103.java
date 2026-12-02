import image.PixelUtils;import image.implementations.*;import java.util.*;
public class PixelUtilityControls {public static void main(String[] args){
 boolean transposeFailed=false;try{PixelUtils.transpose1dAs2d(new byte[]{1,2,3,4,5,6},3,2);}catch(ArrayIndexOutOfBoundsException e){transposeFailed=true;}if(!transposeFailed)throw new AssertionError();
 boolean cropRejected=false;try{new GreyscaleImage(new byte[]{1,2,3,4},2,2).extractSubimage(0,0,0,0);}catch(IllegalArgumentException e){cropRejected=true;}if(!cropRejected)throw new AssertionError();
 int overflow=PixelUtils.safeMult(Integer.MIN_VALUE,-1);if(overflow!=Integer.MIN_VALUE)throw new AssertionError();
 byte[] placed=PixelUtils.emplaceSubimageAlphaMask(new byte[8],4,2,new byte[]{10,20},0,0,1,0,new byte[]{1,1});if(placed[0]!=0||placed[1]!=10||placed[2]!=20)throw new AssertionError();
 YCbCrImage bad=new YCbCrImage(new GreyscaleImage(2,2),new GreyscaleImage(1,4),new GreyscaleImage(4,1));if(bad.getWidth()!=2||bad.getCb().getWidth()!=1)throw new AssertionError();
 System.out.println("transpose3x2_bounds_failure=true; proper1x1crop_rejected=true; safeMult_MIN_times_minus1="+overflow+"; masked_insert_shifted_right=true; equal_area_mismatched_channel_shapes_accepted=true");
}}