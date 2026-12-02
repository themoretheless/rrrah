import attack.convolutions.*;import attack.other.*;import image.implementations.*;
public class FilterControls {public static void main(String[] args){
 KernelFactory<GreyscaleImage> factory=new KernelFactory<>();if(factory.averageBlurKernel(3,EdgeMode.WRAP).getSideLength()!=9)throw new AssertionError();
 float[] zero=ConvolutionKernel.normalizeKernel(new float[]{0,0,0});for(float x:zero)if(!Float.isNaN(x))throw new AssertionError();
 boolean recursion=false;try{new InseperableKernel<GreyscaleImage>(3).apply(new GreyscaleImage(3,3));}catch(StackOverflowError e){recursion=true;}if(!recursion)throw new AssertionError();
 boolean tiny=false;try{new BilinearBlurAttack<GreyscaleImage>().applyToChannel(new GreyscaleImage(1,1));}catch(ArrayIndexOutOfBoundsException e){tiny=true;}if(!tiny)throw new AssertionError();
 float[] gauss=factory.gaussianBlurKernel(3,1).getKernel();if(gauss[0]==gauss[8])throw new AssertionError();
 System.out.println("requested_average_side3_actual=9; zero_kernel_normalizes_to_NaN=true; apply_stack_overflow=true; bilinear1x1_bounds_failure=true; gaussian3x3_opposite_corners_unequal=true");
}}